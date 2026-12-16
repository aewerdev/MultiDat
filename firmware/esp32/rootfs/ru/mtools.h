/*
 * mtools.h — доступ к железу платы MultiDat из программ RCC.
 *
 *   #include <mtools.h>
 *
 * Заголовок встроен в прошивку (cat mtools.h). Функции ниже — встроенные
 * в компилятор RCC; без #include <mtools.h> они недоступны.
 * Ошибки возвращаются отрицательным числом -errno (как в ядре BSD).
 */

/* ---------------------------------------------------------------- GPIO */

#define INPUT          0
#define OUTPUT         1
#define INPUT_PULLUP   2
#define INPUT_PULLDOWN 3
#define LOW            0
#define HIGH           1
#define LED_BUILTIN    2      /* синий светодиод ESP32 DevKit */

void pinMode(int pin, int mode);        /* режим вывода */
void digitalWrite(int pin, int value);  /* LOW / HIGH */
int  digitalRead(int pin);              /* 0 / 1 */

/* Нельзя трогать выводы флеш-памяти (6..11) и консоли (1, 3): -EPERM.
 * GPIO 34..39 — только вход. */

/* ---------------------------------------------------------------- Wi-Fi */

int    wifiConnected();   /* 1 — есть связь и IP-адрес */
string wifiSSID();        /* имя сети */
string wifiIP();          /* "192.168.1.42" или "" */
int    wifiRSSI();        /* уровень сигнала, дБм */
string wifiMAC();         /* "d0:ef:76:…" */

/* Подключение к сети — командой wli (нужен root):
 *   sudo wli wifi connect "Сеть" --pwd                                   */

/* ---------------------------------------------------------------- TCP */

int    tcpListen(int port);              /* слушать порт; < 1024 — только root */
int    tcpAccept(int sd);                /* ждать клиента → новый дескриптор */
int    tcpConnect(string host, int port);/* соединиться (имя или IP) */
int    tcpSend(int sd, string data);     /* отправить всё; → число байт */
string tcpRecv(int sd);                  /* до 512 байт; "" — закрыто */
string tcpPeer(int sd);                  /* "адрес:порт" собеседника */
void   tcpClose(int sd);

/* Пример — встроенный веб-сервер: cat httpd.c; sudo rcc httpd.c -r */

/* ---------------------------------------------------------------- система */

string hostname();        /* имя узла */
int    uptime();          /* секунд с загрузки */
