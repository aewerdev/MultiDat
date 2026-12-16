# RCC — Robustly Compactized C

Компилятор подмножества C (с `string`, `vector`, `<cmath>`, `cout`/`cin` из
C++), который работает **на самом микроконтроллере**: исходник из tmpfs за
один проход превращается в машинный код Xtensa прямо в IRAM-слот. Без кучи и
без промежуточных файлов. Рабочая память компилятора — около 18 КБ.

```
# cat > hello.c
int main() { printf("Привет, %s!\n", "ESP32"); return 0; }
^D
# rcc hello.c -r
rcc: hello.c -> hello (слот 0): код 1100 Б, данные 24 Б, функций 1, 0 мс
Привет, ESP32!
[exit 0]
# hello            ← программа доступна по имени, пока слот не занят
```

С Mac: `mdat cc prog.c [аргументы]` передаёт файл и запускает `rcc prog.c -r`.

## «Robustly»: надёжность

В языке нет указателей. Ошибки выполнения не портят память, а завершают
процесс с понятным сообщением и номером строки:

* индексы массивов, `string` и `vector` проверяются (`индекс 5, размер 5`);
* деление и остаток на ноль;
* переполнение стека: пролог каждой функции сверяет sp с границей;
* нехватка памяти, `pop_back()` у пустого контейнера, `stoi("abc")`.

Ядро всегда освобождает память процесса при выходе (и при `^C`/`kill`).
Лимит кучи на процесс задаётся так: `rctl -a user:0:memoryuse:deny=N`.

## Язык

**Типы:** `int` (32 бит; `long`, `short`, `unsigned` — синонимы),
`char`, `bool`, `float` и `double` (одинарная точность),
`string`, `vector<T>` (T — int, char, bool, float/double, string),
массивы `T a[N]` с инициализаторами `{…}` и `char s[] = "…"`.
Есть `const`, `#define ИМЯ значение`, глобальные переменные.

**Операторы:** все арифметические, битовые и логические (`&&`/`||` —
сокращённое вычисление), сравнения, `?:`, `++`/`--`, составные присваивания,
приведения `(int)x`.

**Управление:** `if`/`else`, `while`, `do … while`, `for`, `switch`/`case`/`default`,
`break`, `continue`, `return`.

**Функции:** до 6 параметров; передача по значению (string/vector копируются)
или по ссылке `int&`, `string&`, `vector<int>&`. Разрешены рекурсия и прототипы.

**string:** `+`, `+=`, сравнения, `s[i]`, `length/size`, `empty`, `push_back`,
`pop_back`, `append`, `substr`, `find` (`string::npos`), `insert`, `erase`, `clear`,
`at`, `front`, `back`, `c_str`, `compare`; `to_string`, `stoi`, `stof`,
`string(n, c)`.

**vector:** `v[i]`, `push_back`, `pop_back`, `size`, `empty`, `clear`, `at`,
`front`, `back`, `insert(i, x)`, `erase(i)`, `resize`, `vector<T> v(n, x)`,
`= {…}`, `sort(v)` / `sort(v.begin(), v.end())`, `reverse`.
`vector<char>` и `vector<bool>` хранятся побайтно.

**cmath:** `sqrt sin cos tan asin acos atan atan2 exp exp2 log log10 log2 pow
fabs floor ceil round trunc fmod hypot fmin fmax sinh cosh tanh cbrt isnan
isinf`, константы `M_PI M_E M_SQRT2 …`, `abs min max swap`.

**Ввод-вывод:** `printf` (формат разбирается при компиляции: `%d %i %u %x
%X %c %f %e %g %s %%`, флаги `- 0 +`, ширина, точность), `puts`, `putchar`,
`cout << … << endl`, `cin >> x`, `getline(cin, s)`.

**Система:** `millis()`, `delay(ms)`, `sleep(s)`, `rand()`, `srand()`,
`getpid()`, `exit(n)`, `args()` (строка аргументов).

**Не поддерживается:** указатели, `struct`, многомерные массивы, `vector<vector<…>>`,
`auto`, `goto`, препроцессор, кроме `#define`/`#include` (последний игнорируется).

## Устройство

* `src/lex.rs`: лексер (UTF-8 в строках, `#define`, шестнадцатеричные и восьмеричные литералы).
* `src/cg.rs`: однопроходный разбор с одновременной генерацией кода.
  Выражения вычисляются на «стеке регистров» a2..a7, которые сохраняются
  при `call8`. Код использует оконный ABI Xtensa: `entry`/`retw`,
  `call8`/`callx8`. Пул литералов L32R лежит в начале слота. Переходы
  вперёд дописываются в конце.
* `src/rt.rs`: среда выполнения (строки, векторы, printf/float, cmath).
  Она обобщена по `Env`, поэтому одна и та же реализация работает
  и в ядре, и в эмуляторе на хосте.
* `src/abi.rs`: таблица функций среды, коды ошибок, спецификаторы printf.

## Отладка на Mac

`examples/rcch.rs` содержит эмулятор того подмножества Xtensa, которое
порождает RCC. Он вызывает ту же `rcc::rt`, а стек (6 КБ) и лимит кучи
(24 КБ) у него такие же, как на плате. Эмулятор находит утечки и двойные
освобождения.

```sh
cargo run --features std --example rcch -- run prog.c [арг]   # выполнить
cargo run --features std --example rcch -- dis prog.c         # дизассемблировать (XTENSA_OBJDUMP)
cargo run --features std --example rcch -- test tests/c       # регрессионные тесты (*.c → *.out)
```

Для проверки русской диагностики добавьте `MDAT_LANG=ru` перед командой.
В этом режиме тест использует `NN_name.ru.out`, если такой файл есть,
иначе берёт общий эталон `NN_name.out`.
