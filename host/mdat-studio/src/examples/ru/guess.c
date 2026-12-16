// Интерактивная игра: введите число в поле ввода под выводом.
int main() {
    srand(millis());
    int secret = rand() % 100 + 1;
    printf("Я загадал число от 1 до 100. Угадайте!\n");
    for (int tries = 1; tries <= 7; tries++) {
        printf("Попытка %d: ", tries);
        int x;
        cin >> x;
        if (x == secret) { printf("Верно за %d попыток!\n", tries); return 0; }
        cout << (x < secret ? "Больше" : "Меньше") << endl;
    }
    printf("Не угадали: было %d\n", secret);
    return 1;
}
