# MultiDat

Утилита для микроконтроллеров (ESP32, позже Raspberry Pi Pico 2 W) и
UNIX-подобная прошивка для них. Всё написано на Rust. Архитектура ядра взята
у 4.4BSD → FreeBSD/NetBSD.

```
abi/              mdat-abi: общий ABI ядра и программ (SysTable, сигналы, errno)
lang/             mdat-lang: выбор языка для платы, RCC, mdat и Studio
rcc/              RCC — компилятор подмножества C прямо на плате (см. rcc/README.md)
firmware/esp32/   ядро MultiDat для ESP32 (Xtensa LX6)
  src/kern/       proc, sched_4bsd, kern_synch, kern_clock, kern_sig, kern_exit,
                  kern_exec, kern_sysctl, kern_resource, sys_generic, tty,
                  subr_prf (msgbuf), init_main (SYSINIT), machdep (cpu_switch),
                  subr_heap (куча процессов), tmpfs, rcc_drv + rcc_rt (компилятор)
  src/sh/         системная оболочка (pid 2)
host/mdat/        хост-утилита: компилятор-конвейер, загрузчик, консоль, прошивка
host/mdat-studio/ MultiDat Studio — GUI на GTK4/libadwaita (см. host/mdat-studio/README.md)
userland/mdat-rt/ crt0 + тонкая libc для программ
userland/hello, userland/clock  примеры программ
```

## Язык интерфейса

По умолчанию MultiDat использует английский. На плате команда `lang`
показывает текущий язык. Команды `lang ru` и `lang en` переключают его
одновременно для USB и SSH до перезагрузки. Чтобы сохранить выбор,
выполните `sudo lang ru --save` или `sudo lang en --save`.
После смены языка пересоберите нужный встроенный пример, например
`rcc httpd.c -r 8080`.

На компьютере язык задаётся независимо от платы при запуске программы.

```sh
MDAT_LANG=ru host/mdat/target/release/mdat help
MDAT_LANG=ru host/mdat-studio/target/release/mdat-studio
```

## Быстрый старт (macOS, Intel)

```sh
# Тулчейн: Rust с бэкендом Xtensa (espup; на Intel-Mac последняя сборка — 1.90)
espup install --toolchain-version 1.90.0.0
cargo install espflash

cd host/mdat && cargo build --release && cd ../..
(cd firmware/esp32 && . ~/export-esp.sh && cargo build --release)
host/mdat/target/release/mdat flash              # прошить ядро
host/mdat/target/release/mdat run userland/hello Мир   # собрать → загрузить → запустить
host/mdat/target/release/mdat cc rcc/tests/c/05_string.c   # C → компиляция на плате
host/mdat/target/release/mdat console            # sh платы (выход Ctrl-])
```

`mdat run` собирает программу rustc'ом прямо в машинный код Xtensa под адреса
свободного слота (компоновка при установке, без перемещающего загрузчика),
передаёт код по USB-Serial с CRC-32 и запускает её отдельным процессом.

## SSH на ESP32

Подключите плату к доверенной локальной сети через USB-консоль.
Команда `sudo wli wifi connect "Имя сети" --pwd` запросит пароль без эха.
Посмотрите IPv4-адрес командой `wli`. При потере связи плата повторяет
подключение к сохранённой сети. Ручное отключение отменяет повторы до
следующего подключения или перезагрузки.

Сервер принимает один ключ Ed25519 для `user`. Прямой вход под `root` и
вход по паролю отключены. Для `sudo` сначала задайте пароль пользователя
командой `passwd` в USB-консоли. Закройте консоль перед запуском `mdat sh`.

```sh
# Создайте ключ, только если у вас ещё нет подходящего.
ssh-keygen -t ed25519 -f ~/.ssh/multidat_ed25519
mdat=host/mdat/target/release/mdat
"$mdat" sh sshd authorize "$(cut -d ' ' -f 1,2 ~/.ssh/multidat_ed25519.pub)"
"$mdat" sh sshd status
# Сверьте отпечаток ключа хоста по USB при первом входе.
"$mdat" sh sshd status | sed -n 's/^host key: //p' | ssh-keygen -lf -
ip=$("$mdat" sh wli | sed -n 's/.*inet \([0-9.]*\)\/.*/\1/p')
ssh -i ~/.ssh/multidat_ed25519 "user@$ip"
ssh -i ~/.ssh/multidat_ed25519 "user@$ip" uptime
```

Ключи хоста и разрешённый открытый ключ
сохраняются в секторе настроек flash. После получения адреса по DHCP
сервер слушает TCP/22. Повторный `sshd authorize` заменяет ключ.
Команда `sshd off` на USB-консоли отзывает доступ и останавливает сервер.

Доступен один сеанс, интерактивный или с одной командой. Тайм-аут
бездействия составляет 15 минут. Для выхода используйте `exit` или Ctrl+D.
SFTP и пересылка портов не поддерживаются. У платы нет изоляции памяти
процессов. Выдавайте ключ только доверенному оператору.

### Проверка SSH и HTTP на плате

Вместо `<IP>` подставьте адрес из `wli`. В оболочке платы запустите
`rcc httpd.c -r 8080`, откройте
`http://<IP>:8080/` и отправьте форму. Отзыв появится в том же терминале.
Остановите сервер сочетанием Ctrl+C.

Автоматическая проверка требует свободного слота, Python 3, OpenSSH и curl.
После первого входа и выхода выполните на компьютере
`python3 firmware/esp32/tests/ssh_http.py <IP> -i ~/.ssh/multidat_ed25519`.

## RCC: C на самой плате

Компилятор RCC встроен в ядро. `rcc файл.c -r` компилирует исходник из
tmpfs прямо в машинный код Xtensa в свободном слоте и запускает его.
Сам компилятор работает отдельным процессом `rcc`. В языке есть переменные,
типы, циклы, логические конструкции, функции, `string`, `vector`, `<cmath>`,
`printf` и `cout`/`cin`. Индексы, деление на ноль и стек проверяются во
время выполнения. Подробности — в [rcc/README.md](rcc/README.md).

Файлы на плате: `ls`, `cat файл`, `cat > файл` (ввод до ^D), `rm`.
С Mac: `mdat put файл` и `mdat cc файл.c`.

## MultiDat Studio (GUI)

MultiDat Studio — GTK4/libadwaita-приложение на Rust. В нём три вкладки:

- **Редактор** RCC. Ошибка компиляции подсвечивается уже при наборе.
  Программу можно запустить двумя способами:
  - во встроенном эмуляторе Xtensa;
  - на плате: исходник передаётся туда, компилируется RCC и запускается, а ввод
    и вывод видны в той же панели.
- **Консоль** sh платы.
- **Плата**: процессы, слоты, файлы tmpfs и vmstat.

Из шапки выбирается порт и прошивается плата.

```sh
host/mdat-studio/setup-gtk.sh      # один раз: GTK4 + libadwaita + GtkSourceView 5 в ~/.local/mdat-gtk
host/mdat-studio/build.sh && host/mdat-studio/target/release/mdat-studio
```

## Ядро 0.1

* Вытесняющая многозадачность: таймер CCOMPARE0, hz=200, квант hz/10;
  переключение контекста подменой кадра прерывания xtensa-lx-rt.
* Планировщик 4BSD: 16 очередей × 4 приоритета + битовая карта, p_estcpu,
  schedcpu с decay-фильтром по loadavg, nice, %CPU с затуханием ccpu.
* `struct proc`: SIDL/SRUN/SSLEEP/SSTOP/SZOMB, tsleep/wakeup на каналах,
  таймауты, wait/зомби/сироты → init, сигналы (INT, TERM, KILL, STOP, CONT, XCPU…).
* Жёсткие лимиты: kern.maxproc=14, 6 стеков по 6 КБ с канарейками
  (работающий sshd занимает четыре блока, удалённая оболочка ещё один),
  4 слота × (16 КБ IRAM + 8 КБ DRAM), куча процессов 32 КБ, tmpfs 12 КБ;
  мягкие — `rctl` (maxproc, cputime, memoryuse).
* sysctl (kern.*, vm.*, hw.*), dmesg (msgbuf), uptime/loadavg, ps, kill,
  renice, vmstat; tty в каноническом режиме (^C, ^U, ^D, эхо).

Чего пока нет: защиты памяти (MPU/PID), постоянной файловой системы (tmpfs
и слоты — в RAM, теряются при перезагрузке), второго ядра ЦП.

## Известное про плату

При открытии порта macOS поднимает DTR и RTS; mdat снимает сначала RTS, потом
DTR — иначе схема автосброса DevKit перезагрузит ESP32. Включение Wi-Fi через
текущий USB-хаб даёт brownout — нужен прямой кабель или хаб с питанием.
