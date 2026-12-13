int main() {
    int n = 20000;
    vector<bool> comp(n + 1, false);
    int t0 = millis();
    int cnt = 0;
    for (int i = 2; i <= n; i++) {
        if (comp[i]) continue;
        cnt++;
        for (int j = i * 2; j <= n; j += i) comp[j] = true;
    }
    int arr[800];
    for (int i = 0; i < 800; i++) arr[i] = (i * 7919) % 2003;
    long sum = 0;
    for (int r = 0; r < 50; r++) for (int i = 0; i < 800; i++) sum += arr[i] ^ r;
    float f = 0;
    for (int i = 1; i < 2000; i++) f += sqrt(i) / i;
    printf("primes=%d sum=%d f=%.3f\n", cnt, sum, f);
    printf("ms=%d\n", millis() - t0 >= 0);
    return 0;
}
