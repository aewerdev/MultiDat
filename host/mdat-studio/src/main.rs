//! MultiDat Studio — GTK4/libadwaita-приложение для работы с платами MultiDat:
//! редактор RCC с проверкой «на лету», запуск в эмуляторе и на плате,
//! консоль sh, монитор процессов/слотов/tmpfs, прошивка.

use mdat_lang::tr;
mod ui;
mod worker;

use adw::prelude::*;
use gtk::{gdk, gio, glib};

const APP_ID: &str = "org.multidat.Studio";

const CSS: &str = r#"
textview.code, textview.code text { font-family: "SF Mono", Menlo, "DejaVu Sans Mono", monospace; font-size: 13px; }
textview.term, textview.term text {
    font-family: "SF Mono", Menlo, "DejaVu Sans Mono", monospace; font-size: 12px;
    background-color: #161618; color: #dcdcdc;
}
entry.mono { font-family: "SF Mono", Menlo, monospace; }
label.mono { font-family: "SF Mono", Menlo, monospace; font-size: 12px; }
.status-ok { color: @success_color; }
.status-err { color: @error_color; }
.pane-header { padding: 4px 8px; }
.filename { font-weight: bold; }
"#;

fn main() -> glib::ExitCode {
    // GTK не из системного префикса (conda-forge, ~/.local/mdat-gtk): подсказываем,
    // где лежат иконки и схемы GSettings.
    if let Some(prefix) = option_env!("MDAT_GTK_PREFIX") {
        let share = format!("{prefix}/share");
        let dirs = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
        if !dirs.split(':').any(|d| d == share) {
            std::env::set_var("XDG_DATA_DIRS", format!("{share}:{dirs}"));
        }
    }
    let app = adw::Application::builder()
        .application_id(APP_ID)
        // На macOS D-Bus нет: без NON_UNIQUE регистрация приложения висит.
        .flags(gio::ApplicationFlags::NON_UNIQUE | gio::ApplicationFlags::HANDLES_OPEN)
        .build();
    app.connect_startup(|_| {
        sourceview5::init();
        let css = gtk::CssProvider::new();
        css.load_from_string(CSS);
        gtk::style_context_add_provider_for_display(
            &gdk::Display::default().expect(tr!("no display available", "нет дисплея")),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::PreferDark);
    });
    app.connect_activate(|app| {
        ui::Ui::build(app, None);
    });
    app.connect_open(|app, files, _| {
        ui::Ui::build(app, files.first().and_then(|f| f.path()));
    });
    app.set_accels_for_action("win.open", &["<Meta>o", "<Control>o"]);
    app.set_accels_for_action("win.save", &["<Meta>s", "<Control>s"]);
    app.set_accels_for_action("win.save-as", &["<Meta><Shift>s", "<Control><Shift>s"]);
    app.set_accels_for_action("win.new", &["<Meta>n", "<Control>n"]);
    app.set_accels_for_action("win.run-emu", &["F5", "<Meta>r", "<Control>r"]);
    app.set_accels_for_action("win.run-board", &["<Shift>F5", "<Meta><Shift>r", "<Control><Shift>r"]);
    app.set_accels_for_action("win.stop", &["<Meta>period", "<Control>period"]);
    app.set_accels_for_action("window.close", &["<Meta>w", "<Control>w"]);
    app.set_accels_for_action("app.quit", &["<Meta>q", "<Control>q"]);
    let quit = gio::SimpleAction::new("quit", None);
    quit.connect_activate(glib::clone!(#[weak] app, move |_, _| app.quit()));
    app.add_action(&quit);
    app.run()
}
