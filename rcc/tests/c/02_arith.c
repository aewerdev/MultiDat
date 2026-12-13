int sq(int x) { return x * x; }
int main() {
    int a = 7, b = 3;
    printf("%d %d %d %d %d\n", a + b, a - b, a * b, a / b, a % b);
    printf("%d %d %d %d %d\n", a & b, a | b, a ^ b, a << 2, -a >> 1);
    printf("%d %d %d\n", sq(a), -sq(b), ~a);
    int big = 100000;
    printf("%d %d\n", big * 3, big - 2000000);
    a += 5; b *= a; a -= 1; b %= 7;
    printf("%d %d\n", a, b);
    int i = 0;
    printf("%d %d %d\n", i++, i, ++i);
    printf("%5d|%-5d|%05d|%x|%X|%c\n", 42, 42, 42, 255, 255, 'A');
    return a;
}
