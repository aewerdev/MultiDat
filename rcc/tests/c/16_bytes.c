int main() {
    vector<char> cs = {'d', 'a', 'c', 'b'};
    sort(cs);
    cs.push_back('z');
    cs[0] = cs[0] + 1;
    for (int i = 0; i < cs.size(); i++) putchar(cs[i]);
    putchar('\n');
    vector<bool> f(10, true);
    f[3] = false;
    f.erase(0);
    f.insert(0, false);
    reverse(f);
    int c = 0;
    for (int i = 0; i < f.size(); i++) c = c * 2 + f[i];
    printf("%d %d %d\n", c, f.size(), f.back());
    vector<char> copy = cs;
    copy.pop_back();
    printf("%d %d\n", copy.size(), cs.size());
    vector<int> big;
    for (int i = 0; i < 100000; i++) big.push_back(i);
    return 0;
}
