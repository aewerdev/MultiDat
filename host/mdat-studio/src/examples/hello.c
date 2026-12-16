// RCC can compile this program directly on the ESP32.
int main() {
    printf("Hello, MultiDat! pid=%d\n", getpid());
    for (int i = 1; i <= 5; i++) {
        printf("%d squared = %d\n", i, i * i);
    }
    return 0;
}
