string rev(string s) { string r; for (int i = s.size() - 1; i >= 0; i--) r += s[i]; return r; }
string pick(vector<string> v, int i) { return v[i]; }
string upto(int n) { if (n == 0) return ""; return upto(n - 1) + to_string(n); }
void addTo(vector<string>& v, string s) { v.push_back(s + s); }
int count(string s, char c) { int k = 0; for (int i = 0; i < s.length(); i++) if (s[i] == c) k++; return k; }
vector<int> mk() { vector<int> a = {3, 1, 2}; return a; }
int main() {
    cout << rev("abc") + rev("xy") << endl;
    cout << rev(rev("same")).length() << endl;
    vector<string> v = {"a", "bb", "ccc"};
    cout << pick(v, 2) << pick(v, 0).size() << endl;
    cout << upto(5) << endl;
    addTo(v, "q");
    cout << v.back() << v.size() << endl;
    for (int i = 0; i < 10; i++) {
        string tmp = "t" + to_string(i);
        if (i == 2) continue;
        vector<int> junk(i);
        if (i == 7) break;
        while (true) { string in = tmp; if (in.size() > 0) break; }
    }
    cout << count("banana", 'a') << endl;
    cout << mk()[0] << mk().size() << endl;
    cout << string("xy").length() << string('z') << string(3, '-') << endl;
    string a = "A";
    a = a + a;
    a = a;
    a = rev(a + "B");
    cout << a << endl;
    v[0] = v[1];
    v[1] = "new";
    v.pop_back();
    string p = v.pop_back();
    cout << p << v.size() << v[0] << v[1] << endl;
    vector<int> m = mk();
    m = mk();
    vector<int> m2 = m;
    m2.push_back(9);
    swap(m, m2);
    cout << m.size() << m2.size() << endl;
    cout << (rev("ab") == "ba") << rev("ab").find("a") << endl;
    string s1 = "x";
    s1.append(rev("zy"));
    s1.insert(0, rev("12"));
    cout << s1 << stoi(rev("21")) << endl;
    string q = true ? rev("ok") : "no";
    cout << q << endl;
    vector<string> big;
    for (int i = 0; i < 50; i++) big.push_back(to_string(i * i));
    big.erase(3);
    big.resize(10);
    big.insert(0, rev("zz"));
    sort(big);
    cout << big[0] << big.size() << big[9] << endl;
    switch (big.size()) { case 11: { string inner = "in"; cout << inner << endl; break; } default: break; }
    return 0;
}
