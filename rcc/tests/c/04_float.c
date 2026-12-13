#include <cmath>
float area(float r) { return M_PI * r * r; }
int main() {
    float x = 2;
    double y = 0.5;
    printf("%f %f %.2f\n", x, y, x * y + 1);
    printf("%g %g %e\n", area(1.0), 1.0 / 3, 12345.678);
    printf("%.3f %.3f %.3f\n", sqrt(2.0), sin(M_PI / 2), pow(2, 10));
    printf("%d %d\n", (int)3.99, (int)-2.5);
    float s = 0;
    for (int i = 1; i <= 100; i++) s += 1.0 / i;
    printf("%.4f\n", s);
    printf("%d %d\n", x > y, floor(-1.5) == -2);
    cout << 3.25 << " " << 1e10 << " " << 0.0001 << endl;
    printf("%g %g\n", fmin(3, 4), hypot(3, 4));
    x++;
    printf("%.1f\n", x);
    return 0;
}
