// Blink the on-board LED (GPIO 2). Press Ctrl+C to stop.
#include <mtools.h>

int main() {
    pinMode(LED_BUILTIN, OUTPUT);
    int n = 0;
    while (true) {
        digitalWrite(LED_BUILTIN, n % 2);
        printf("LED %s\n", n % 2 ? "on" : "off");
        n++;
        delay(500);
    }
    return 0;
}
