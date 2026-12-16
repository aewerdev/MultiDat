// Привет из RCC: компилируется прямо на ESP32.
int main() {
    printf("Привет, MultiDat! pid=%d\n", getpid());
    for (int i = 1; i <= 5; i++) {
        printf("%d в квадрате = %d\n", i, i * i);
    }
    return 0;
}
