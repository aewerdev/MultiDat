int main() {
    int n;
    cin >> n;
    int s = 0;
    for (int i = 0; i < n; i++) { int x; cin >> x; s += x; }
    string w;
    cin >> w;
    float f;
    cin >> f;
    string line;
    getline(cin, line);
    getline(cin, line);
    cout << "sum=" << s << " word=" << w << " f=" << f * 2 << " line=[" << line << "]" << endl;
    return 0;
}
