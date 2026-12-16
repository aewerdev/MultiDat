/*
 * mtools.h — MultiDat board functions for RCC.
 * Include <mtools.h> to enable these compiler built-ins.
 * Errors return a negative errno value.
 */

#define INPUT          0
#define OUTPUT         1
#define INPUT_PULLUP   2
#define INPUT_PULLDOWN 3
#define LOW            0
#define HIGH           1
#define LED_BUILTIN    2      /* Blue LED on the ESP32 DevKit. */

/* Pins 6..11 (flash) and 1, 3 (console) return -EPERM.
 * GPIO 34..39 are input only. */
void pinMode(int pin, int mode);
void digitalWrite(int pin, int value);  /* LOW / HIGH */
int  digitalRead(int pin);              /* 0 / 1 */

/* Connect with sudo wli wifi connect "SSID" --pwd in the board shell. */
int    wifiConnected();   /* 1 if associated and assigned an IP address */
string wifiSSID();
string wifiIP();          /* IPv4 address or an empty string */
int    wifiRSSI();        /* Signal strength in dBm */
string wifiMAC();

/* TCP example: rcc httpd.c -r 8080 */
int    tcpListen(int port);              /* Ports below 1024 require root. */
int    tcpAccept(int sd);                /* Wait for a client and return its descriptor. */
int    tcpConnect(string host, int port);/* Hostname or IP address */
int    tcpSend(int sd, string data);     /* Send all data and return the byte count. */
string tcpRecv(int sd);                  /* Up to 512 bytes, empty on close or error. */
string tcpPeer(int sd);                  /* Remote address:port */
void   tcpClose(int sd);

string hostname();
int    uptime();          /* Seconds since boot */
