// blink.c — мигаем встроенным светодиодом (GPIO 2). Остановить: ^C.
#include <mtools.h>

int main() {
    pinMode(LED_BUILTIN, OUTPUT);
    int n = 0;
    while (true) {
        digitalWrite(LED_BUILTIN, n % 2);
        printf("светодиод %s\n", n % 2 ? "вкл" : "выкл");
        n++;
        delay(500);
    }
    return 0;
}
