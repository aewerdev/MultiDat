// Type a number in the input field below the output.
int main() {
    srand(millis());
    int secret = rand() % 100 + 1;
    printf("Guess the number from 1 to 100!\n");
    for (int tries = 1; tries <= 7; tries++) {
        printf("Attempt %d: ", tries);
        int x;
        cin >> x;
        if (x == secret) { printf("Correct! Attempts: %d\n", tries); return 0; }
        cout << (x < secret ? "Higher" : "Lower") << endl;
    }
    printf("Out of guesses. The number was %d\n", secret);
    return 1;
}
