//! Окно MultiDat Studio: три страницы (Редактор, Консоль, Плата) и шапка
//! с выбором порта, подключением и прошивкой.

use mdat_lang::tr;
use crate::worker::{self, Cmd, Ev, Query};
use adw::prelude::*;
use gtk::{gdk, gio, glib, pango};
use sourceview5::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

fn examples() -> [(&'static str, &'static str); 5] {
    if mdat_lang::russian() {
        [
            ("hello.c", include_str!("examples/ru/hello.c")),
            ("primes.c", include_str!("examples/ru/primes.c")),
            ("strings.c", include_str!("examples/ru/strings.c")),
            ("math.c", include_str!("examples/ru/math.c")),
            ("guess.c", include_str!("examples/ru/guess.c")),
        ]
    } else {
        [
            ("hello.c", include_str!("examples/hello.c")),
            ("primes.c", include_str!("examples/primes.c")),
            ("strings.c", include_str!("examples/strings.c")),
            ("math.c", include_str!("examples/math.c")),
            ("guess.c", include_str!("examples/guess.c")),
        ]
    }
}

/// Сколько символов держать в панелях вывода.
const OUT_MAX: i32 = 400_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Run {
    Idle,
    Emu,
    Board,
}

/// Работающая в эмуляторе программа.
struct EmuRun {
    stop: Arc<AtomicBool>,
    input: mpsc::Sender<Vec<u8>>,
}

pub struct Ui {
    win: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    stack: adw::ViewStack,
    cmd: mpsc::Sender<Cmd>,

    // Шапка.
    ports: gtk::StringList,
    port_dd: gtk::DropDown,
    connect_btn: gtk::Button,
    connected: Cell<bool>,
    port: RefCell<String>,
    board_busy: Cell<bool>,

    // Редактор.
    buf: sourceview5::Buffer,
    view: sourceview5::View,
    file: RefCell<Option<PathBuf>>,
    title: gtk::Label,
    status: gtk::Label,
    err_tag: gtk::TextTag,
    check_gen: Cell<u32>,
    args: gtk::Entry,
    out: gtk::TextView,
    input: gtk::Entry,
    run: Cell<Run>,
    run_started: Cell<Option<Instant>>,
    emu: RefCell<Option<EmuRun>>,
    /// Пропустить эхо команды `rcc …` в выводе платы.
    skip_echo: Cell<bool>,

    // Консоль.
    con: gtk::TextView,
    con_entry: gtk::Entry,
    history: RefCell<Vec<String>>,
    hist_pos: Cell<usize>,

    // Плата.
    board_stack: gtk::Stack,
    ps_list: gtk::ListBox,
    slots_list: gtk::ListBox,
    files_list: gtk::ListBox,
    sys_label: gtk::Label,
    uptime_label: gtk::Label,
}

impl Ui {
    pub fn build(app: &adw::Application, open: Option<PathBuf>) -> Rc<Ui> {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (ev_tx, ev_rx) = async_channel::unbounded();
        worker::spawn(cmd_rx, ev_tx);

        // ---- шапка ----
        let ports = gtk::StringList::new(&[]);
        let port_dd = gtk::DropDown::builder().model(&ports).tooltip_text(tr!("Serial port", "Последовательный порт")).build();
        let refresh_ports = gtk::Button::builder().icon_name("view-refresh-symbolic").tooltip_text(tr!("Refresh port list", "Обновить список портов")).build();
        let connect_btn = gtk::Button::with_label(tr!("Connect", "Подключить"));
        connect_btn.add_css_class("suggested-action");
        let flash_btn = gtk::Button::builder().label(tr!("Flash…", "Прошить…")).tooltip_text(tr!("Flash MultiDat firmware (espflash)", "Записать прошивку MultiDat (espflash)")).build();

        let stack = adw::ViewStack::new();
        let switcher = adw::ViewSwitcher::builder().stack(&stack).policy(adw::ViewSwitcherPolicy::Wide).build();
        let header = adw::HeaderBar::builder().title_widget(&switcher).build();
        header.pack_start(&port_dd);
        header.pack_start(&refresh_ports);
        header.pack_start(&connect_btn);
        let menu = gio::Menu::new();
        menu.append(Some(tr!("New File", "Новый файл")), Some("win.new"));
        menu.append(Some(tr!("Open…", "Открыть…")), Some("win.open"));
        menu.append(Some(tr!("Save", "Сохранить")), Some("win.save"));
        menu.append(Some(tr!("Save As…", "Сохранить как…")), Some("win.save-as"));
        menu.append(Some(tr!("Upload File to Board", "Положить файл на плату")), Some("win.put"));
        menu.append(Some(tr!("Quit", "Выход")), Some("app.quit"));
        header.pack_end(&gtk::MenuButton::builder().icon_name("open-menu-symbolic").menu_model(&menu).build());
        header.pack_end(&flash_btn);

        // ---- редактор ----
        let buf = sourceview5::Buffer::new(None);
        if let Some(lang) = sourceview5::LanguageManager::default().language("cpp") {
            buf.set_language(Some(&lang));
        }
        let sm = sourceview5::StyleSchemeManager::default();
        if let Some(s) = sm.scheme("Adwaita-dark").or_else(|| sm.scheme("oblivion")).or_else(|| sm.scheme("classic-dark")) {
            buf.set_style_scheme(Some(&s));
        }
        buf.set_highlight_matching_brackets(true);
        let err_tag = gtk::TextTag::builder()
            .name("rcc-error")
            .underline(pango::Underline::Error)
            .background_rgba(&gdk::RGBA::new(0.88, 0.11, 0.14, 0.22))
            .build();
        buf.tag_table().add(&err_tag);
        let view = sourceview5::View::with_buffer(&buf);
        view.set_show_line_numbers(true);
        view.set_highlight_current_line(true);
        view.set_auto_indent(true);
        view.set_indent_on_tab(true);
        view.set_tab_width(4);
        view.set_indent_width(4);
        view.set_insert_spaces_instead_of_tabs(true);
        view.set_monospace(true);
        view.set_vexpand(true);
        view.set_top_margin(6);
        view.add_css_class("code");

        let title = gtk::Label::builder().label(tr!("untitled.c", "без имени.c")).css_classes(["filename"]).build();
        let ex_menu = gio::Menu::new();
        for (i, (name, _)) in examples().iter().enumerate() {
            let it = gio::MenuItem::new(Some(name), None);
            it.set_action_and_target_value(Some("win.example"), Some(&(i as i32).to_variant()));
            ex_menu.append_item(&it);
        }
        let ex_btn = gtk::MenuButton::builder().label(tr!("Examples", "Примеры")).menu_model(&ex_menu).build();
        let open_btn = gtk::Button::builder().icon_name("document-open-symbolic").tooltip_text(tr!("Open (⌘O)", "Открыть (⌘O)")).action_name("win.open").build();
        let save_btn = gtk::Button::builder().icon_name("document-save-symbolic").tooltip_text(tr!("Save (⌘S)", "Сохранить (⌘S)")).action_name("win.save").build();
        let args = gtk::Entry::builder().placeholder_text(tr!("arguments", "аргументы")).width_chars(14).tooltip_text(tr!("Command-line arguments (argv)", "Аргументы командной строки (argv)")).build();
        args.add_css_class("mono");
        let run_emu_btn = gtk::Button::builder().label(tr!("▶ Emulator", "▶ Эмулятор")).tooltip_text(tr!("Run in the Xtensa emulator (F5)", "Запустить в эмуляторе Xtensa (F5)")).action_name("win.run-emu").build();
        run_emu_btn.add_css_class("suggested-action");
        let run_board_btn = gtk::Button::builder().label(tr!("▶ Board", "▶ На плате")).tooltip_text(tr!("Compile with RCC and run on the board (⇧F5)", "Скомпилировать RCC на плате и запустить (⇧F5)")).action_name("win.run-board").build();
        let stop_btn = gtk::Button::builder().label(tr!("■ Stop", "■ Стоп")).tooltip_text(tr!("Stop program (⌘.)", "Остановить программу (⌘.)")).action_name("win.stop").build();
        stop_btn.add_css_class("destructive-action");

        let tb = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        tb.add_css_class("toolbar");
        tb.append(&open_btn);
        tb.append(&save_btn);
        tb.append(&ex_btn);
        tb.append(&gtk::Separator::new(gtk::Orientation::Vertical));
        tb.append(&title);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        tb.append(&spacer);
        tb.append(&args);
        tb.append(&run_emu_btn);
        tb.append(&run_board_btn);
        tb.append(&stop_btn);

        let status = gtk::Label::builder().xalign(0.0).ellipsize(pango::EllipsizeMode::End).build();
        status.add_css_class("mono");
        let status_bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        status_bar.add_css_class("pane-header");
        status_bar.append(&status);

        let code_scroll = gtk::ScrolledWindow::builder().child(&view).vexpand(true).build();
        let code_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        code_box.append(&code_scroll);
        code_box.append(&status_bar);

        let out = term_view();
        let out_scroll = gtk::ScrolledWindow::builder().child(&out).vexpand(true).build();
        let input = gtk::Entry::builder().placeholder_text(tr!("program input (press Enter to send)", "ввод программы (Enter — отправить строку)")).hexpand(true).build();
        input.add_css_class("mono");
        let eof_btn = gtk::Button::builder().label("^D").tooltip_text(tr!("End of input (EOF)", "Конец ввода (EOF)")).build();
        let clear_out = gtk::Button::builder().icon_name("edit-clear-all-symbolic").tooltip_text(tr!("Clear output", "Очистить вывод")).build();
        let in_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        in_row.add_css_class("toolbar");
        in_row.append(&input);
        in_row.append(&eof_btn);
        in_row.append(&clear_out);
        let out_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        out_box.append(&out_scroll);
        out_box.append(&in_row);

        let paned = gtk::Paned::builder()
            .orientation(gtk::Orientation::Vertical)
            .start_child(&code_box)
            .end_child(&out_box)
            .resize_end_child(false)
            .shrink_end_child(false)
            .position(430)
            .vexpand(true)
            .build();
        let editor_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        editor_page.append(&tb);
        editor_page.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        editor_page.append(&paned);
        stack.add_titled_with_icon(&editor_page, Some("editor"), tr!("Editor", "Редактор"), "accessories-text-editor-symbolic");

        // ---- консоль ----
        let con = term_view();
        let con_scroll = gtk::ScrolledWindow::builder().child(&con).vexpand(true).build();
        let con_entry = gtk::Entry::builder().placeholder_text(tr!("sh command — help, ps, ls, rcc file.c -r …", "команда sh — help, ps, ls, rcc файл.c -r …")).hexpand(true).build();
        con_entry.add_css_class("mono");
        let con_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        con_row.add_css_class("toolbar");
        con_row.append(&con_entry);
        let ctrl_c = gtk::Button::builder().label("^C").tooltip_text(tr!("Interrupt (SIGINT)", "Прервать (SIGINT)")).build();
        let ctrl_d = gtk::Button::builder().label("^D").tooltip_text(tr!("End of input", "Конец ввода")).build();
        let clear_con = gtk::Button::builder().icon_name("edit-clear-all-symbolic").tooltip_text(tr!("Clear", "Очистить")).build();
        con_row.append(&ctrl_c);
        con_row.append(&ctrl_d);
        con_row.append(&clear_con);
        let con_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        con_page.append(&con_scroll);
        con_page.append(&con_row);
        stack.add_titled_with_icon(&con_page, Some("console"), tr!("Console", "Консоль"), "utilities-terminal-symbolic");

        // ---- плата ----
        let ps_list = boxed_list();
        let slots_list = boxed_list();
        let files_list = boxed_list();
        let sys_label = gtk::Label::builder().xalign(0.0).selectable(true).wrap(true).build();
        sys_label.add_css_class("mono");
        let uptime_label = gtk::Label::builder().xalign(0.0).build();
        uptime_label.add_css_class("dim-label");
        let refresh_board = gtk::Button::builder().icon_name("view-refresh-symbolic").tooltip_text(tr!("Refresh", "Обновить")).valign(gtk::Align::Center).build();
        refresh_board.add_css_class("flat");

        let g_ps = adw::PreferencesGroup::builder().title(tr!("Processes", "Процессы")).header_suffix(&refresh_board).build();
        g_ps.add(&ps_list);
        let g_slots = adw::PreferencesGroup::builder().title(tr!("Program Slots", "Слоты программ")).description(tr!("Compiled programs in IRAM", "Скомпилированные программы в IRAM")).build();
        g_slots.add(&slots_list);
        let g_files = adw::PreferencesGroup::builder().title(tr!("Files (tmpfs)", "Файлы (tmpfs)")).build();
        g_files.add(&files_list);
        let g_sys = adw::PreferencesGroup::builder().title(tr!("System", "Система")).build();
        g_sys.add(&uptime_label);
        g_sys.add(&sys_label);
        let left = gtk::Box::new(gtk::Orientation::Vertical, 24);
        left.append(&g_ps);
        left.append(&g_slots);
        let right = gtk::Box::new(gtk::Orientation::Vertical, 24);
        right.append(&g_files);
        right.append(&g_sys);
        left.set_hexpand(true);
        right.set_hexpand(true);
        let cols = gtk::Box::new(gtk::Orientation::Horizontal, 24);
        cols.set_homogeneous(true);
        cols.set_margin_top(18);
        cols.set_margin_bottom(18);
        cols.set_margin_start(18);
        cols.set_margin_end(18);
        cols.append(&left);
        cols.append(&right);
        let board_on = gtk::ScrolledWindow::builder().child(&cols).hscrollbar_policy(gtk::PolicyType::Never).build();
        let board_off = adw::StatusPage::builder()
            .icon_name("network-offline-symbolic")
            .title(tr!("Board Disconnected", "Плата не подключена"))
            .description(tr!("Select a port in the header and click Connect.", "Выберите порт в шапке и нажмите «Подключить»."))
            .build();
        let board_stack = gtk::Stack::new();
        board_stack.add_named(&board_off, Some("off"));
        board_stack.add_named(&board_on, Some("on"));
        board_stack.set_visible_child_name("off");
        stack.add_titled_with_icon(&board_stack, Some("board"), tr!("Board", "Плата"), "computer-symbolic");

        // ---- окно ----
        let tv = adw::ToolbarView::new();
        tv.add_top_bar(&header);
        tv.set_content(Some(&stack));
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&tv));
        let win = adw::ApplicationWindow::builder()
            .application(app)
            .title("MultiDat Studio")
            .default_width(1100)
            .default_height(780)
            .content(&toasts)
            .build();

        let ui = Rc::new(Ui {
            win,
            toasts,
            stack,
            cmd: cmd_tx,
            ports,
            port_dd,
            connect_btn,
            connected: Cell::new(false),
            port: RefCell::new(String::new()),
            board_busy: Cell::new(false),
            buf,
            view,
            file: RefCell::new(None),
            title,
            status,
            err_tag,
            check_gen: Cell::new(0),
            args,
            out,
            input,
            run: Cell::new(Run::Idle),
            run_started: Cell::new(None),
            emu: RefCell::new(None),
            skip_echo: Cell::new(false),
            con,
            con_entry,
            history: RefCell::new(vec![]),
            hist_pos: Cell::new(0),
            board_stack,
            ps_list,
            slots_list,
            files_list,
            sys_label,
            uptime_label,
        });

        // ---- сигналы ----
        refresh_ports.connect_clicked(glib::clone!(#[strong] ui, move |_| ui.refresh_ports()));
        ui.connect_btn.connect_clicked(glib::clone!(#[strong] ui, move |_| ui.toggle_connect()));
        flash_btn.connect_clicked(glib::clone!(#[strong] ui, move |_| ui.flash_dialog()));
        refresh_board.connect_clicked(glib::clone!(#[strong] ui, move |_| ui.refresh_board()));
        ui.buf.connect_changed(glib::clone!(#[strong] ui, move |_| ui.schedule_check()));
        ui.buf.connect_modified_changed(glib::clone!(#[strong] ui, move |_| ui.update_title()));
        ui.input.connect_activate(glib::clone!(#[strong] ui, move |e| {
            let line = e.text().to_string();
            e.set_text("");
            ui.send_input(&line);
        }));
        eof_btn.connect_clicked(glib::clone!(#[strong] ui, move |_| ui.send_eof()));
        clear_out.connect_clicked(glib::clone!(#[strong] ui, move |_| ui.out.buffer().set_text("")));
        ui.con_entry.connect_activate(glib::clone!(#[strong] ui, move |e| {
            let line = e.text().to_string();
            e.set_text("");
            ui.console_line(line);
        }));
        let keys = gtk::EventControllerKey::new();
        keys.connect_key_pressed(glib::clone!(#[strong] ui, move |_, key, _, _| {
            match key {
                gdk::Key::Up => ui.history_step(-1),
                gdk::Key::Down => ui.history_step(1),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        }));
        ui.con_entry.add_controller(keys);
        ctrl_c.connect_clicked(glib::clone!(#[strong] ui, move |_| ui.send(Cmd::Raw(vec![3]))));
        ctrl_d.connect_clicked(glib::clone!(#[strong] ui, move |_| ui.send(Cmd::Raw(vec![4]))));
        clear_con.connect_clicked(glib::clone!(#[strong] ui, move |_| ui.con.buffer().set_text("")));
        ui.stack.connect_visible_child_name_notify(glib::clone!(#[strong] ui, move |s| {
            match s.visible_child_name().as_deref() {
                Some("board") => ui.refresh_board(),
                Some("console") => {
                    ui.con_entry.grab_focus();
                }
                _ => {}
            }
        }));
        ui.install_actions();

        // События потока платы.
        glib::spawn_future_local(glib::clone!(#[strong] ui, async move {
            while let Ok(ev) = ev_rx.recv().await {
                ui.on_event(ev);
            }
        }));
        // Автообновление страницы «Плата».
        glib::timeout_add_seconds_local(3, glib::clone!(#[strong] ui, move || {
            if ui.stack.visible_child_name().as_deref() == Some("board") {
                ui.refresh_board();
            }
            glib::ControlFlow::Continue
        }));

        ui.refresh_ports();
        match open {
            Some(p) => ui.load_path(&p),
            None => ui.load_text(None, "hello.c", examples()[0].1),
        }
        ui.update_buttons();
        ui.win.present();
        ui.view.grab_focus();
        if let Ok(path) = std::env::var("MDAT_STUDIO_SNAPSHOT") {
            ui.debug_snapshot(path);
        }
        ui
    }

    fn install_actions(self: &Rc<Self>) {
        let add = |name: &str, f: Box<dyn Fn(&Rc<Ui>)>| {
            let a = gio::SimpleAction::new(name, None);
            let ui = self.clone();
            a.connect_activate(move |_, _| f(&ui));
            self.win.add_action(&a);
        };
        add("new", Box::new(|ui| ui.confirm_discard(|ui| ui.load_text(None, tr!("untitled.c", "без имени.c"), "int main() {\n    \n    return 0;\n}\n"))));
        add("open", Box::new(|ui| ui.confirm_discard(|ui| ui.open_dialog())));
        add("save", Box::new(|ui| ui.save(false)));
        add("save-as", Box::new(|ui| ui.save(true)));
        add("put", Box::new(|ui| ui.put_current()));
        add("run-emu", Box::new(|ui| ui.run_emu()));
        add("run-board", Box::new(|ui| ui.run_board()));
        add("stop", Box::new(|ui| ui.stop()));
        let ex = gio::SimpleAction::new("example", Some(glib::VariantTy::INT32));
        let ui = self.clone();
        ex.connect_activate(move |_, v| {
            let i = v.and_then(|v| v.get::<i32>()).unwrap_or(0) as usize;
            if let Some(&(name, text)) = examples().get(i) {
                ui.confirm_discard(move |ui| ui.load_text(None, name, text));
            }
        });
        self.win.add_action(&ex);
    }

    /// Отладка без доступа к экрану: `MDAT_STUDIO_SNAPSHOT=out.png` рендерит окно
    /// в PNG. `MDAT_STUDIO_SCRIPT` — действия через `|`: `page:board`, `run-emu`,
    /// `example:N`, `connect`, `wait:мс`, `input:текст`, `shot:файл.png`.
    fn debug_snapshot(self: &Rc<Self>, path: String) {
        let script = std::env::var("MDAT_STUDIO_SCRIPT").unwrap_or_default();
        let mut steps: VecDeque<String> = script.split('|').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        steps.push_back("wait:800".into());
        steps.push_back(format!("shot:{path}"));
        steps.push_back("quit".into());
        let ui = self.clone();
        let steps = RefCell::new(steps);
        fn next(ui: Rc<Ui>, steps: RefCell<VecDeque<String>>) {
            let Some(step) = steps.borrow_mut().pop_front() else { return };
            let (k, v) = step.split_once(':').unwrap_or((step.as_str(), ""));
            let mut delay = 150;
            match k {
                "page" => ui.stack.set_visible_child_name(v),
                "run-emu" => ui.run_emu(),
                "run-board" => ui.run_board(),
                "stop" => ui.stop(),
                "example" => {
                    let i: usize = v.parse().unwrap_or(0);
                    ui.load_text(None, examples()[i].0, examples()[i].1);
                }
                "text" => ui.buf.set_text(&v.replace("\\n", "\n")),
                "connect" => ui.toggle_connect(),
                "ctrl-c" => ui.send(Cmd::Raw(vec![3])),
                "console" => ui.console_line(v.to_string()),
                "input" => ui.send_input(v),
                "wait" => delay = v.parse().unwrap_or(500),
                "shot" => {
                    let w = ui.win.width();
                    let h = ui.win.height();
                    let p = gtk::WidgetPaintable::new(Some(&ui.win));
                    let snap = gtk::Snapshot::new();
                    p.snapshot(&snap, w as f64, h as f64);
                    if let (Some(node), Some(r)) = (snap.to_node(), ui.win.native().and_then(|n| n.renderer())) {
                        let tex = r.render_texture(node, None);
                        match tex.save_to_png(v) {
                            Ok(()) => eprintln!("snapshot: {v} ({w}x{h})"),
                            Err(e) => eprintln!("snapshot: {e}"),
                        }
                    }
                }
                "quit" => {
                    ui.win.close();
                    return;
                }
                _ => tr!(eprintln, "script: unknown step {step}", "script: непонятный шаг {step}"),
            }
            glib::timeout_add_local_once(Duration::from_millis(delay), move || next(ui, steps));
        }
        glib::timeout_add_local_once(Duration::from_millis(500), move || next(ui, steps));
    }

    // ---------- общее ----------

    fn send(&self, c: Cmd) {
        let _ = self.cmd.send(c);
    }

    fn toast(&self, msg: &str) {
        let t = adw::Toast::new(msg);
        t.set_timeout(4);
        self.toasts.add_toast(t);
    }

    fn update_buttons(&self) {
        let idle = self.run.get() == Run::Idle;
        let conn = self.connected.get();
        let act = |n: &str, on: bool| {
            if let Some(a) = self.win.lookup_action(n).and_downcast::<gio::SimpleAction>() {
                a.set_enabled(on);
            }
        };
        act("run-emu", idle);
        act("run-board", idle && conn);
        act("stop", !idle);
        act("put", conn);
        self.args.set_sensitive(idle);
        self.input.set_sensitive(!idle);
        self.connect_btn.set_label(if conn { tr!("Disconnect", "Отключить") } else { tr!("Connect", "Подключить") });
        if conn {
            self.connect_btn.remove_css_class("suggested-action");
        } else {
            self.connect_btn.add_css_class("suggested-action");
        }
        self.port_dd.set_sensitive(!conn);
        self.board_stack.set_visible_child_name(if conn { "on" } else { "off" });
    }

    // ---------- порт ----------

    fn refresh_ports(&self) {
        let names = mdat::board::port_names();
        let cur = self.selected_port();
        self.ports.splice(0, self.ports.n_items(), &names.iter().map(String::as_str).collect::<Vec<_>>());
        if let Some(i) = cur.and_then(|c| names.iter().position(|n| *n == c)) {
            self.port_dd.set_selected(i as u32);
        }
        if names.is_empty() {
            self.toast(tr!("No serial ports found. Connect a board.", "Последовательные порты не найдены — подключите плату"));
        }
    }

    fn selected_port(&self) -> Option<String> {
        self.port_dd.selected_item().and_downcast::<gtk::StringObject>().map(|s| s.string().to_string())
    }

    fn toggle_connect(&self) {
        if self.connected.get() {
            self.send(Cmd::Disconnect);
        } else if let Some(p) = self.selected_port() {
            self.connect_btn.set_sensitive(false);
            self.send(Cmd::Connect(p));
        } else {
            self.toast(tr!("Select a port first", "Сначала выберите порт"));
        }
    }

    // ---------- события платы ----------

    fn on_event(self: &Rc<Self>, ev: Ev) {
        match ev {
            Ev::Connected(p) => {
                self.connected.set(true);
                self.connect_btn.set_sensitive(true);
                self.toast(&tr!(format, "Connected to {p}", "Подключено: {p}"));
                *self.port.borrow_mut() = p;
                self.update_buttons();
                if self.stack.visible_child_name().as_deref() == Some("board") {
                    self.refresh_board();
                }
            }
            Ev::Disconnected(why) => {
                self.connected.set(false);
                self.connect_btn.set_sensitive(true);
                self.board_busy.set(false);
                if self.run.get() == Run::Board {
                    self.finish_run(tr!("── board disconnected ──\n", "── связь с платой прервана ──\n"), "err");
                }
                if let Some(w) = why {
                    self.toast(&w);
                }
                self.update_buttons();
            }
            Ev::Output(text) => {
                append(&self.con, &text, None);
                if self.run.get() == Run::Board {
                    let mut t = text.as_str();
                    if self.skip_echo.get() {
                        match t.find('\n') {
                            Some(i) => {
                                t = &t[i + 1..];
                                self.skip_echo.set(false);
                            }
                            None => t = "",
                        }
                    }
                    if let Some(i) = t.find("[exit ") {
                        t = &t[..i];
                    }
                    append(&self.out, t, None);
                }
            }
            Ev::Exit(code) => {
                if self.run.get() == Run::Board {
                    let ms = self.run_started.get().map(|t| t.elapsed().as_millis()).unwrap_or(0);
                    let (msg, tag) = exit_text(code);
                    self.finish_run(&tr!(format,
                        "── {msg} · {ms} ms (including compilation and upload) ──\n",
                        "── {msg} · {ms} мс (с компиляцией и передачей) ──\n"), tag);
                }
            }
            Ev::Busy(b) => {
                self.board_busy.set(b);
                if !b && self.run.get() == Run::Board {
                    self.finish_run(tr!("── program finished ──\n", "── программа завершена ──\n"), "sys");
                }
            }
            Ev::QueryResult(q, lines) => self.show_query(q, lines),
            Ev::File(name, text) => {
                let ui = self.clone();
                self.confirm_discard(move |_| {
                    ui.load_text(None, &name, &text);
                    ui.stack.set_visible_child_name("editor");
                    ui.toast(&tr!(format,
                        "Loaded {name} from the board. Press ⌘⇧S to save locally.",
                        "{name} загружен с платы (сохраните локально через ⌘⇧S)"));
                });
            }
            Ev::Toast(m) => self.toast(&m),
            Ev::FlashDone(ok) => {
                self.toast(if ok { tr!("Firmware flashed. Restarting the board…", "Прошивка записана, плата перезагружается…") } else { tr!("Flashing failed. See the console for details.", "Прошивка не удалась — подробности в консоли") });
            }
        }
    }

    // ---------- консоль ----------

    fn console_line(&self, line: String) {
        if !self.connected.get() {
            self.toast(tr!("Board Disconnected", "Плата не подключена"));
            return;
        }
        if !line.trim().is_empty() {
            let mut h = self.history.borrow_mut();
            if h.last() != Some(&line) {
                h.push(line.clone());
            }
            self.hist_pos.set(h.len());
        }
        self.send(Cmd::Line(line));
    }

    fn history_step(&self, d: i32) {
        let h = self.history.borrow();
        if h.is_empty() {
            return;
        }
        let pos = (self.hist_pos.get() as i32 + d).clamp(0, h.len() as i32) as usize;
        self.hist_pos.set(pos);
        self.con_entry.set_text(h.get(pos).map(String::as_str).unwrap_or(""));
        self.con_entry.set_position(-1);
    }

    // ---------- страница «Плата» ----------

    fn refresh_board(&self) {
        if !self.connected.get() || self.board_busy.get() || self.run.get() != Run::Idle {
            return;
        }
        for q in [Query::Ps, Query::Slots, Query::Ls, Query::Vmstat, Query::Uptime] {
            self.send(Cmd::Query(q));
        }
    }

    fn show_query(self: &Rc<Self>, q: Query, lines: Vec<String>) {
        match q {
            Query::Ps => {
                self.ps_list.remove_all();
                for l in lines.iter().skip(1) {
                    let f: Vec<&str> = l.split_whitespace().collect();
                    if f.len() < 10 {
                        continue;
                    }
                    let (pid, stat, cpu, time, wchan, stk, comm) = (f[0], f[2], f[5], f[6], f[7], f[8], f[9..].join(" "));
                    let row = adw::ActionRow::builder()
                        .title(format!("{comm}"))
                        .subtitle(tr!(format,
                            "PID {pid} · {stat} · CPU {cpu}% · {time} · stack {stk}{}",
                            "PID {pid} · {stat} · CPU {cpu}% · {time} · стек {stk}{}", if wchan != "-" { tr!(format, " · waiting for {wchan}", " · ждёт {wchan}") } else { String::new() }))
                        .build();
                    row.add_prefix(&badge(pid));
                    let pid: i32 = pid.parse().unwrap_or(0);
                    if pid > 1 && comm != "sh" {
                        let kill = gtk::Button::builder().icon_name("process-stop-symbolic").tooltip_text("kill").valign(gtk::Align::Center).build();
                        kill.add_css_class("flat");
                        let ui = self.clone();
                        kill.connect_clicked(move |_| {
                            ui.send(Cmd::Line(format!("kill {pid}")));
                            ui.send(Cmd::Query(Query::Ps));
                        });
                        row.add_suffix(&kill);
                    }
                    self.ps_list.append(&row);
                }
            }
            Query::Slots => {
                self.slots_list.remove_all();
                for l in &lines {
                    let f: Vec<&str> = l.split_whitespace().collect();
                    if f.len() < 3 || f[0] != "SLOT" {
                        continue;
                    }
                    let n = f[1];
                    let row = adw::ActionRow::new();
                    row.add_prefix(&badge(n));
                    if f[2] == "free" {
                        row.set_title(tr!("free", "свободен"));
                        row.add_css_class("dim-label");
                    } else {
                        let name = f.get(5).copied().unwrap_or("?");
                        // `data=` встречается дважды (адрес/размер и размер образа): берём последний.
                        let kv = |k: &str| f.iter().rev().find_map(|x| x.strip_prefix(k)).unwrap_or("?");
                        row.set_title(name);
                        row.set_subtitle(&tr!(format, "{} B code · {} B data · {} B bss · {} runs", "код {} Б · данные {} Б · bss {} Б · запусков {}", kv("code="), kv("data="), kv("bss="), kv("runs=")));
                        let run = gtk::Button::builder().icon_name("media-playback-start-symbolic").tooltip_text(tr!("Run in console", "Запустить в консоли")).valign(gtk::Align::Center).build();
                        run.add_css_class("flat");
                        let ui = self.clone();
                        let n = n.to_string();
                        run.connect_clicked(move |_| {
                            ui.send(Cmd::Line(format!("exec {n}")));
                            ui.stack.set_visible_child_name("console");
                        });
                        row.add_suffix(&run);
                    }
                    self.slots_list.append(&row);
                }
            }
            Query::Ls => {
                self.files_list.remove_all();
                let mut any = false;
                // Сводка ls идёт последней. Языки платы и Studio могут отличаться.
                let (total, files) = match lines.split_last() {
                    Some((line, files)) if line.contains(" files, ") || line.contains(" файлов, ") => (Some(line), files),
                    _ => (None, lines.as_slice()),
                };
                for l in files {
                    let mut it = l.split_whitespace();
                    let (Some(size), Some(name)) = (it.next(), it.next()) else { continue };
                    if size.parse::<u32>().is_err() {
                        continue;
                    }
                    any = true;
                    let row = adw::ActionRow::builder().title(name).subtitle(tr!(format, "{size} B", "{size} Б")).build();
                    row.add_prefix(&gtk::Image::from_icon_name(if name.ends_with(".c") { "text-x-csrc-symbolic" } else { "text-x-generic-symbolic" }));
                    let name = name.to_string();
                    let open = gtk::Button::builder().icon_name("document-open-symbolic").tooltip_text(tr!("Open in editor", "Открыть в редакторе")).valign(gtk::Align::Center).build();
                    open.add_css_class("flat");
                    let ui = self.clone();
                    let n2 = name.clone();
                    open.connect_clicked(move |_| ui.send(Cmd::Cat(n2.clone())));
                    row.add_suffix(&open);
                    let del = gtk::Button::builder().icon_name("user-trash-symbolic").tooltip_text(tr!("Delete", "Удалить")).valign(gtk::Align::Center).build();
                    del.add_css_class("flat");
                    let ui = self.clone();
                    del.connect_clicked(move |_| {
                        ui.send(Cmd::Line(format!("rm {name}")));
                        ui.send(Cmd::Query(Query::Ls));
                        ui.send(Cmd::Query(Query::Vmstat));
                    });
                    row.add_suffix(&del);
                    self.files_list.append(&row);
                }
                if !any {
                    self.files_list.append(&adw::ActionRow::builder().title(tr!("Empty", "пусто")).css_classes(["dim-label"]).build());
                }
                if let Some(total) = total {
                    let row = adw::ActionRow::builder().title(total.trim()).css_classes(["dim-label"]).build();
                    self.files_list.append(&row);
                }
            }
            Query::Vmstat => {
                let text: Vec<&str> = lines.iter().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
                self.sys_label.set_text(&text.join("\n"));
            }
            Query::Uptime => {
                self.uptime_label.set_text(lines.first().map(|s| s.trim()).unwrap_or(""));
            }
        }
    }

    // ---------- редактор: файлы ----------

    fn source(&self) -> String {
        self.buf.text(&self.buf.start_iter(), &self.buf.end_iter(), false).to_string()
    }

    fn file_name(&self) -> String {
        self.title.text().trim_end_matches(" •").to_string()
    }

    fn update_title(&self) {
        let name = self.file_name();
        let m = self.buf.is_modified();
        self.title.set_text(&if m { format!("{name} •") } else { name.clone() });
        self.win.set_title(Some(&format!("{name}{} — MultiDat Studio", if m { " •" } else { "" })));
    }

    fn load_text(&self, path: Option<PathBuf>, name: &str, text: &str) {
        self.buf.begin_irreversible_action();
        self.buf.set_text(text);
        self.buf.end_irreversible_action();
        self.buf.place_cursor(&self.buf.start_iter());
        *self.file.borrow_mut() = path;
        self.title.set_text(name);
        self.buf.set_modified(false);
        self.update_title();
        self.check_now();
    }

    fn load_path(&self, p: &Path) {
        match std::fs::read(p) {
            Ok(b) => {
                let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                self.load_text(Some(p.to_path_buf()), &name, &String::from_utf8_lossy(&b));
            }
            Err(e) => self.toast(&format!("{}: {e}", p.display())),
        }
    }

    fn c_filters() -> gio::ListStore {
        let f = gtk::FileFilter::new();
        f.set_name(Some(tr!("C source files", "Исходники C")));
        f.add_pattern("*.c");
        f.add_pattern("*.h");
        let all = gtk::FileFilter::new();
        all.set_name(Some(tr!("All files", "Все файлы")));
        all.add_pattern("*");
        let l = gio::ListStore::new::<gtk::FileFilter>();
        l.append(&f);
        l.append(&all);
        l
    }

    fn open_dialog(self: &Rc<Self>) {
        let d = gtk::FileDialog::builder().title(tr!("Open Source File", "Открыть исходник")).filters(&Self::c_filters()).modal(true).build();
        let ui = self.clone();
        glib::spawn_future_local(async move {
            if let Ok(f) = d.open_future(Some(&ui.win)).await {
                if let Some(p) = f.path() {
                    ui.load_path(&p);
                }
            }
        });
    }

    fn save(self: &Rc<Self>, ask: bool) {
        let cur = self.file.borrow().clone();
        match cur {
            Some(p) if !ask => self.write_to(&p),
            _ => {
                let d = gtk::FileDialog::builder().title(tr!("Save Source File", "Сохранить исходник")).initial_name(self.file_name()).modal(true).build();
                let ui = self.clone();
                glib::spawn_future_local(async move {
                    if let Ok(f) = d.save_future(Some(&ui.win)).await {
                        if let Some(p) = f.path() {
                            ui.write_to(&p);
                        }
                    }
                });
            }
        }
    }

    fn write_to(&self, p: &Path) {
        match std::fs::write(p, self.source()) {
            Ok(()) => {
                *self.file.borrow_mut() = Some(p.to_path_buf());
                self.title.set_text(&p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
                self.buf.set_modified(false);
                self.update_title();
                self.toast(&tr!(format, "Saved {}", "Сохранено: {}", p.display()));
            }
            Err(e) => self.toast(&tr!(format, "Could not save file: {e}", "Не сохранилось: {e}")),
        }
    }

    /// Выполнить `then`, если несохранённых изменений нет или пользователь согласен их потерять.
    fn confirm_discard(self: &Rc<Self>, then: impl FnOnce(&Rc<Ui>) + 'static) {
        if !self.buf.is_modified() {
            then(self);
            return;
        }
        let d = adw::AlertDialog::new(Some(tr!("Unsaved Changes", "Несохранённые изменения")), Some(&tr!(format, "Changes to '{}' will be lost.", "Изменения в «{}» будут потеряны.", self.file_name())));
        d.add_responses(&[("cancel", tr!("Cancel", "Отмена")), ("discard", tr!("Discard", "Не сохранять"))]);
        d.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        d.set_default_response(Some("cancel"));
        d.set_close_response("cancel");
        let ui = self.clone();
        glib::spawn_future_local(async move {
            if d.choose_future(Some(&ui.win)).await == "discard" {
                then(&ui);
            }
        });
    }

    fn put_current(&self) {
        let (file, _) = names_for(&self.file_name());
        self.send(Cmd::Put { name: file, bytes: self.source().into_bytes() });
    }

    // ---------- проверка на лету ----------

    fn schedule_check(self: &Rc<Self>) {
        let g = self.check_gen.get().wrapping_add(1);
        self.check_gen.set(g);
        let ui = self.clone();
        glib::timeout_add_local_once(Duration::from_millis(250), move || {
            if ui.check_gen.get() == g {
                ui.check_now();
            }
        });
    }

    fn check_now(&self) {
        let (s, e) = self.buf.bounds();
        self.buf.remove_tag(&self.err_tag, &s, &e);
        let src = self.source();
        let t = Instant::now();
        let r = rcc::emu::build(src.as_bytes());
        let us = t.elapsed().as_micros();
        self.status.remove_css_class("status-ok");
        self.status.remove_css_class("status-err");
        match r {
            Ok(p) => {
                self.status.add_css_class("status-ok");
                self.status.set_text(&tr!(format,
                    "✓ RCC: functions: {} · {} B code + {} B literals, {} B data · {:.1} ms",
                    "✓ RCC: функций {}, код {} Б + литералы {} Б, данные {} Б · {:.1} мс",
                    p.out.funcs,
                    p.out.code_len,
                    p.out.lits * 4,
                    p.out.data_len,
                    us as f64 / 1000.0
                ));
            }
            Err(err) => {
                self.status.add_css_class("status-err");
                self.status.set_text(&format!("✗ {}", rcc::emu::format_error(&err).replace('\n', "\\n")));
                let line = err.line.saturating_sub(1) as i32;
                if let Some(a) = self.buf.iter_at_line(line) {
                    let mut b = a;
                    if !b.ends_line() {
                        b.forward_to_line_end();
                    }
                    // Пустая строка: подсвечиваем хотя бы перевод строки.
                    if a == b {
                        b.forward_char();
                    }
                    self.buf.apply_tag(&self.err_tag, &a, &b);
                }
            }
        }
    }

    // ---------- запуск ----------

    fn begin_run(&self, r: Run, banner: &str) {
        self.out.buffer().set_text("");
        append(&self.out, banner, Some("sys"));
        self.run.set(r);
        self.run_started.set(Some(Instant::now()));
        self.update_buttons();
        self.input.grab_focus();
    }

    fn finish_run(&self, msg: &str, tag: &str) {
        if self.run.get() == Run::Idle {
            return;
        }
        let b = self.out.buffer();
        if b.char_count() > 0 && !b.end_iter().starts_line() {
            append(&self.out, "\n", None);
        }
        append(&self.out, msg, Some(tag));
        self.run.set(Run::Idle);
        self.emu.borrow_mut().take();
        self.update_buttons();
    }

    /// Ошибка компиляции — в панель вывода с указателем на место.
    fn show_compile_error(&self, src: &str, e: &rcc::CompileError) {
        self.out.buffer().set_text("");
        let name = self.file_name();
        append(&self.out, &format!("{name}:{}\n", rcc::emu::format_error(e)), Some("err"));
        if let Some(l) = src.lines().nth(e.line.saturating_sub(1) as usize) {
            append(&self.out, &format!("    {l}\n    {}^\n", " ".repeat(e.col.saturating_sub(1) as usize)), None);
        }
    }

    fn run_emu(self: &Rc<Self>) {
        if self.run.get() != Run::Idle {
            return;
        }
        let src = self.source();
        let prog = match rcc::emu::build(src.as_bytes()) {
            Ok(p) => p,
            Err(e) => {
                self.show_compile_error(&src, &e);
                return;
            }
        };
        let args = self.args.text().to_string();
        self.begin_run(Run::Emu, &tr!(format, "── emulator: {} B code, {} B data ──\n", "── эмулятор: код {} Б, данные {} Б ──\n", prog.out.text_len, prog.out.data_len));

        let stop = Arc::new(AtomicBool::new(false));
        let (itx, irx) = mpsc::channel::<Vec<u8>>();
        let out: Arc<Mutex<Vec<u8>>> = Arc::default();
        let done: Arc<Mutex<Option<(rcc::emu::RunResult, Duration)>>> = Arc::default();
        {
            let stop = stop.clone();
            let out = out.clone();
            let done = done.clone();
            std::thread::Builder::new()
                .name("emu".into())
                .stack_size(8 << 20)
                .spawn(move || {
                    let mut pend: VecDeque<u8> = VecDeque::new();
                    let opts = rcc::emu::RunOpts {
                        args,
                        input: Box::new(move || loop {
                            if let Some(b) = pend.pop_front() {
                                return Some(b);
                            }
                            match irx.recv() {
                                Ok(v) if v.is_empty() => return None,
                                Ok(v) => pend.extend(v),
                                Err(_) => return None,
                            }
                        }),
                        output: Box::new(move |b| {
                            let mut o = out.lock().unwrap();
                            if o.len() < 8 << 20 {
                                o.extend_from_slice(b);
                            }
                        }),
                        stop,
                        max_steps: u64::MAX,
                    };
                    let t = Instant::now();
                    let r = rcc::emu::run(&prog, opts);
                    *done.lock().unwrap() = Some((r, t.elapsed()));
                })
                .expect(tr!("emulator thread", "поток эмулятора"));
        }
        *self.emu.borrow_mut() = Some(EmuRun { stop, input: itx });

        let ui = self.clone();
        let mut pending: Vec<u8> = vec![];
        glib::timeout_add_local(Duration::from_millis(30), move || {
            let finished = done.lock().unwrap().take();
            let chunk = std::mem::take(&mut *out.lock().unwrap());
            if !chunk.is_empty() {
                pending.extend_from_slice(&chunk);
                let valid = match std::str::from_utf8(&pending) {
                    Ok(s) => s.len(),
                    Err(e) if e.error_len().is_none() && finished.is_none() => e.valid_up_to(),
                    Err(_) => pending.len(),
                };
                let bytes: Vec<u8> = pending.drain(..valid).collect();
                append(&ui.out, &String::from_utf8_lossy(&bytes), None);
            }
            match finished {
                None => glib::ControlFlow::Continue,
                Some((r, wall)) => {
                    let esp_ms = r.steps as f64 / 240_000.0;
                    let stats = tr!(format,
                        "{:.0} ms on host, ≈{:.0} ms on ESP32 · {} instructions · {} B peak heap · depth {}",
                        "{:.0} мс на хосте, ≈{:.0} мс на ESP32 · {} инструкций · куча пик {} Б · глубина {}",
                        wall.as_secs_f64() * 1000.0,
                        esp_ms,
                        r.steps,
                        r.heap_peak,
                        r.depth
                    );
                    match r.status {
                        Ok(code) => {
                            let (msg, tag) = exit_text(code);
                            ui.finish_run(&format!("── {msg} · {stats} ──\n"), tag);
                        }
                        Err(m) => ui.finish_run(&tr!(format, "── runtime error: {m} ──\n── {stats} ──\n", "── ошибка выполнения: {m} ──\n── {stats} ──\n"), "err"),
                    }
                    if r.leaks > 0 {
                        append(&ui.out, &tr!(format,
                            "── memory leak: {} heap blocks still allocated ──\n",
                            "── утечка: {} блок(ов) кучи не освобождено ──\n", r.leaks), Some("err"));
                    }
                    glib::ControlFlow::Break
                }
            }
        });
    }

    fn run_board(&self) {
        if self.run.get() != Run::Idle || !self.connected.get() {
            return;
        }
        let src = self.source();
        // Сначала проверяем локально: ошибка видна сразу, плата не трогается.
        if let Err(e) = rcc::emu::build(src.as_bytes()) {
            self.show_compile_error(&src, &e);
            return;
        }
        let (file, prog) = names_for(&self.file_name());
        let args = self.args.text().to_string();
        self.begin_run(Run::Board, &format!("── {}: rcc {file} -o {prog} -r {args}──\n", self.port.borrow()));
        self.skip_echo.set(true);
        self.send(Cmd::RunSource { file, prog, src: src.into_bytes(), args });
    }

    fn stop(&self) {
        match self.run.get() {
            Run::Idle => {}
            Run::Emu => {
                if let Some(e) = self.emu.borrow_mut().take() {
                    e.stop.store(true, Ordering::Relaxed);
                    // Отпускаем ввод: заблокированный на чтении поток получит EOF.
                    drop(e.input);
                }
            }
            Run::Board => self.send(Cmd::Raw(vec![3])),
        }
    }

    fn send_input(&self, line: &str) {
        match self.run.get() {
            Run::Idle => {}
            Run::Emu => {
                append(&self.out, &format!("{line}\n"), Some("in"));
                if let Some(e) = self.emu.borrow().as_ref() {
                    let _ = e.input.send(format!("{line}\n").into_bytes());
                }
            }
            // Плата сама отображает введённое (эхо tty).
            Run::Board => self.send(Cmd::Line(line.to_string())),
        }
    }

    fn send_eof(&self) {
        match self.run.get() {
            Run::Idle => {}
            Run::Emu => {
                append(&self.out, "^D\n", Some("sys"));
                if let Some(e) = self.emu.borrow().as_ref() {
                    let _ = e.input.send(vec![]);
                }
            }
            Run::Board => self.send(Cmd::Raw(vec![4])),
        }
    }

    // ---------- прошивка ----------

    fn flash_dialog(self: &Rc<Self>) {
        let Some(port) = self.selected_port() else {
            self.toast(tr!("Select a port first", "Сначала выберите порт"));
            return;
        };
        let elf = default_firmware();
        let body = match &elf {
            Some(p) => tr!(format,
                "Port: {port}\nImage: {}\n\nThe board will restart and stop all running programs.",
                "Порт: {port}\nОбраз: {}\n\nПлата перезагрузится; работающие программы будут остановлены.", p.display()),
            None => tr!(format,
                "Port: {port}\nNo firmware build found. Select an ELF file.",
                "Порт: {port}\nСобранная прошивка не найдена — выберите ELF-файл."),
        };
        let d = adw::AlertDialog::new(Some(tr!("Flash MultiDat?", "Прошить MultiDat?")), Some(&body));
        d.add_responses(&[("cancel", tr!("Cancel", "Отмена")), ("choose", tr!("Choose File…", "Другой файл…"))]);
        if elf.is_some() {
            d.add_response("flash", tr!("Flash", "Прошить"));
            d.set_response_appearance("flash", adw::ResponseAppearance::Suggested);
            d.set_default_response(Some("flash"));
        }
        d.set_close_response("cancel");
        let ui = self.clone();
        glib::spawn_future_local(async move {
            match d.choose_future(Some(&ui.win)).await.as_str() {
                "flash" => ui.start_flash(port, elf.unwrap()),
                "choose" => {
                    let fd = gtk::FileDialog::builder().title(tr!("Firmware Image (ELF)", "Образ прошивки (ELF)")).modal(true).build();
                    if let Ok(f) = fd.open_future(Some(&ui.win)).await {
                        if let Some(p) = f.path() {
                            ui.start_flash(port, p);
                        }
                    }
                }
                _ => {}
            }
        });
    }

    fn start_flash(&self, port: String, elf: PathBuf) {
        if self.run.get() == Run::Emu {
            self.stop();
        }
        self.stack.set_visible_child_name("console");
        self.toast(tr!("Flashing… See the console for progress.", "Прошивка… ход — в консоли"));
        self.send(Cmd::Flash { port, elf });
    }
}

// ---------- вспомогательное ----------

fn term_view() -> gtk::TextView {
    let v = gtk::TextView::builder()
        .editable(false)
        .cursor_visible(false)
        .monospace(true)
        .wrap_mode(gtk::WrapMode::WordChar)
        .left_margin(8)
        .right_margin(8)
        .top_margin(6)
        .bottom_margin(6)
        .build();
    v.add_css_class("term");
    let b = v.buffer();
    let tt = b.tag_table();
    tt.add(&gtk::TextTag::builder().name("sys").foreground("#8a8f98").style(pango::Style::Italic).build());
    tt.add(&gtk::TextTag::builder().name("err").foreground("#ff6b6b").weight(700).build());
    tt.add(&gtk::TextTag::builder().name("ok").foreground("#7ee08a").build());
    tt.add(&gtk::TextTag::builder().name("in").foreground("#6cc6ff").build());
    b.create_mark(Some("end"), &b.end_iter(), false);
    v
}

/// Дописать текст в конец, ограничить объём и прокрутить вниз.
fn append(v: &gtk::TextView, s: &str, tag: Option<&str>) {
    if s.is_empty() {
        return;
    }
    let b = v.buffer();
    let mut end = b.end_iter();
    match tag {
        Some(t) => b.insert_with_tags_by_name(&mut end, s, &[t]),
        None => b.insert(&mut end, s),
    }
    let n = b.char_count();
    if n > OUT_MAX {
        let mut s = b.start_iter();
        let mut e = b.iter_at_offset(n - OUT_MAX * 3 / 4);
        e.forward_line();
        b.delete(&mut s, &mut e);
    }
    if let Some(m) = b.mark("end") {
        b.move_mark(&m, &b.end_iter());
        v.scroll_mark_onscreen(&m);
    }
}

fn boxed_list() -> gtk::ListBox {
    let l = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
    l.add_css_class("boxed-list");
    l
}

fn badge(text: &str) -> gtk::Label {
    let l = gtk::Label::builder().label(text).width_chars(3).build();
    l.add_css_class("mono");
    l.add_css_class("dim-label");
    l
}

fn exit_text(code: i32) -> (String, &'static str) {
    match code {
        0 => (tr!("exit code 0", "код выхода 0").into(), "ok"),
        130 => (tr!("interrupted (^C)", "прервано (^C)").into(), "sys"),
        134 => (tr!("aborted (SIGABRT), exit code 134", "аварийное завершение (SIGABRT), код 134").into(), "err"),
        c if c > 128 => (tr!(format, "killed by signal {}, exit code {c}", "убито сигналом {}, код {c}", c - 128), "err"),
        c => (tr!(format, "exit code {c}", "код выхода {c}"), "err"),
    }
}

/// Имя файла в tmpfs и имя программы (слота) по имени исходника.
fn names_for(file: &str) -> (String, String) {
    let stem = file.strip_suffix(".c").unwrap_or(file);
    let mut prog: String = stem
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c.to_ascii_lowercase() } else { '_' })
        .take(12)
        .collect();
    if prog.is_empty() || !prog.chars().any(|c| c.is_ascii_alphanumeric()) {
        prog = "prog".into();
    }
    (format!("{prog}.c"), prog)
}

/// Собранная прошивка: $MDAT_FIRMWARE или firmware/esp32 из этого дерева.
fn default_firmware() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("MDAT_FIRMWARE") {
        return Some(PathBuf::from(p));
    }
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../firmware/esp32/target/xtensa-esp32-none-elf/release/multidat");
    p.exists().then(|| p.canonicalize().unwrap_or(p))
}
