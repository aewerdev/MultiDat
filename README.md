# MultiDat

Утилита для микроконтроллеров (ESP32, позже Raspberry Pi Pico 2 W) и
UNIX-подобная прошивка для них. Всё написано на Rust. Архитектура ядра взята
у 4.4BSD → FreeBSD/NetBSD.

```
abi/              mdat-abi: общий ABI ядра и программ (SysTable, сигналы, errno)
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
* Жёсткие лимиты: kern.maxproc=9, 6 стеков по 6 КБ с канарейками,
  4 слота × (16 КБ IRAM + 8 КБ DRAM), куча процессов 32 КБ, tmpfs 12 КБ;
  мягкие — `rctl` (maxproc, cputime, memoryuse).
* sysctl (kern.*, vm.*, hw.*), dmesg (msgbuf), uptime/loadavg, ps, kill,
  renice, vmstat; tty в каноническом режиме (^C, ^U, ^D, эхо).

Чего пока нет: защиты памяти (MPU/PID), постоянной файловой системы (tmpfs
и слоты — в RAM, теряются при перезагрузке), сети, второго ядра ЦП.

## Известное про плату

При открытии порта macOS поднимает DTR и RTS; mdat снимает сначала RTS, потом
DTR — иначе схема автосброса DevKit перезагрузит ESP32. Включение Wi-Fi через
текущий USB-хаб даёт brownout — нужен прямой кабель или хаб с питанием.
