int fib(int n) { if (n < 2) return n; return fib(n - 1) + fib(n - 2); }
int main() {
    for (int i = 0; i < 10; i++) printf("%d ", fib(i));
    printf("\n");
    int n = 0;
    while (1) { n++; if (n == 3) continue; if (n > 6) break; printf("w%d ", n); }
    printf("\n");
    int k = 10;
    do { k -= 3; } while (k > 0);
    printf("k=%d\n", k);
    for (int i = 0; i < 6; i++) {
        switch (i) {
            case 0: printf("zero "); break;
            case 1:
            case 2: printf("small "); break;
            case 5: printf("five "); break;
            default: printf("other ");
        }
    }
    printf("\n");
    int x = 5;
    printf("%d %d %d\n", x > 3 && x < 10, x < 3 || x == 5, !x);
    printf("%d\n", x > 4 ? 100 : 200);
    bool f = x;
    printf("%d\n", f);
    return 0;
}
