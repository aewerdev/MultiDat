// Sieve of Eratosthenes. Each vector<bool> element occupies one byte.
int main() {
    int n = 20000;
    vector<bool> composite(n + 1, false);
    int t0 = millis();
    int count = 0;
    for (int i = 2; i <= n; i++) {
        if (composite[i]) continue;
        count++;
        for (int j = i * 2; j <= n; j += i) composite[j] = true;
    }
    printf("Primes up to %d: %d (in %d ms)\n", n, count, millis() - t0);
    return 0;
}
