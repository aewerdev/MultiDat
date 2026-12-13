#include <vector>
int sum(vector<int>& v) { int s = 0; for (int i = 0; i < v.size(); i++) s += v[i]; return s; }
vector<int> squares(int n) { vector<int> r; for (int i = 0; i < n; i++) r.push_back(i * i); return r; }
int main() {
    vector<int> v = {5, 3, 9, 1};
    v.push_back(7);
    sort(v.begin(), v.end());
    for (int i = 0; i < v.size(); i++) printf("%d ", v[i]);
    printf("| sum=%d\n", sum(v));
    vector<int> q = squares(6);
    q.erase(0);
    q.insert(1, 100);
    reverse(q);
    for (int i = 0; i < q.size(); i++) printf("%d ", q[i]);
    printf("\n");
    vector<string> w;
    w.push_back("pear");
    w.push_back("apple");
    w.push_back("fig");
    sort(w);
    for (int i = 0; i < w.size(); i++) cout << w[i] << " ";
    cout << w[1].length() << endl;
    vector<float> f(3, 1.5);
    f[1] = f[0] * 2;
    printf("%g %g %g\n", f[0], f[1], f[2]);
    vector<string> z(2, "ab");
    z[0] += "c";
    cout << z[0] << z[1] << z.size() << endl;
    int arr[5] = {1, 2, 3};
    arr[4] = arr[0] + arr[2];
    for (int i = 0; i < 5; i++) printf("%d", arr[i]);
    printf("\n");
    char buf[] = "abc";
    buf[1] = 'X';
    printf("%c%c%c\n", buf[0], buf[1], buf[2]);
    v.pop_back();
    printf("%d %d\n", v.back(), v.size());
    printf("%d\n", arr[5]);
    return 0;
}
