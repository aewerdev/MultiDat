bool isEven(int n);
bool isOdd(int n) { if (n == 0) return false; return isEven(n - 1); }
bool isEven(int n) { if (n == 0) return true; return isOdd(n - 1); }
void hanoi(int n, char a, char b, char c, int& moves) {
    if (n == 0) return;
    hanoi(n - 1, a, c, b, moves);
    moves++;
    hanoi(n - 1, c, b, a, moves);
}
string classify(int x) { return x < 0 ? "neg" : x == 0 ? "zero" : "pos"; }
int main() {
    printf("%d %d\n", isEven(10), isOdd(7));
    int moves = 0;
    hanoi(10, 'A', 'B', 'C', moves);
    printf("hanoi %d\n", moves);
    int x = 1;
    { int x = 2; x++; printf("inner %d ", x); }
    printf("outer %d\n", x);
    vector<int> v(5);
    for (int i = 0; i < 5; i++) { v[i] += i * 10; v[i]++; }
    v[2] *= 3; --v[0];
    printf("%d %d %d\n", v[0], v[2], v[4]);
    string s = "abc";
    s[0]++; s[1] += 2; s[2] = s[2] - 32;
    cout << s << endl;
    char c = 'a';
    c += 1; c++;
    printf("%c %d\n", c, c);
    for (int i = 0; i < 4; i++) {
        switch (i % 2) { case 0: continue; default: break; }
        printf("odd %d ", i);
    }
    printf("\n");
    int k = 0;
    do { k++; if (k < 3) continue; break; } while (true);
    printf("k %d\n", k);
    cout << classify(-5) << classify(0) << classify(9) << endl;
    unsigned long big = 4000000000;
    printf("%u %d\n", big, big);
    int h = 0x1F + 010 + 'A';
    printf("%d\n", h);
    float acc = 0;
    vector<float> fv = {0.5, 1.5, 2};
    for (int i = 0; i < fv.size(); i++) acc += fv[i] * fv[i];
    printf("%.2f %d\n", acc, (int)round(acc));
    int a = 5, b = 0;
    if (b != 0 && a / b > 1) printf("never\n");
    printf("%d\n", b == 0 || a / b);
    printf("%s\n", to_string(3.5));
    printf("%d %d\n", INT_MAX, INT_MIN);
    long n = 1;
    for (int i = 0; i < 40; i++) n = n * 3 % 1000003;
    printf("%d\n", n);
    return 0;
}
