#include <cmath>
// Function values and numerical integration.
float f(float x) { return sin(x) * exp(-x / 4); }

int main() {
    printf("  x      sin(x)   sqrt(x)   pow(x,1.5)\n");
    for (float x = 0; x <= 3; x += 0.5) {
        printf("%4.1f  %8.4f  %8.4f  %8.4f\n", x, sin(x), sqrt(x), pow(x, 1.5));
    }
    int n = 1000;
    float a = 0, b = M_PI, h = (b - a) / n, s = 0;
    for (int i = 0; i < n; i++) s += f(a + (i + 0.5) * h) * h;
    printf("∫ sin(x)·e^(-x/4) dx over [0, π] ≈ %.5f\n", s);
    return 0;
}
