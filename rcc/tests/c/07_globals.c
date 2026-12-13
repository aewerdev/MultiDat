#define N 5
const int M = N * 2;
int counter = 3;
float scale = 1.5;
string name = "glob";
vector<int> g = {1, 2, 3};
int tab[N];
void bump() { counter++; g.push_back(counter); }
void swapper(int& a, int& b) { int t = a; a = b; b = t; }
int main() {
    bump(); bump();
    for (int i = 0; i < N; i++) tab[i] = i * M;
    printf("%d %g %d %d\n", counter, scale, g.size(), tab[4]);
    name += "!";
    cout << name << endl;
    int x = 1, y = 2;
    swapper(x, y);
    swap(x, y);
    swap(x, y);
    printf("%d %d %d\n", x, y, min(x, y) + max(3, 4) + abs(-5));
    return 0;
}
