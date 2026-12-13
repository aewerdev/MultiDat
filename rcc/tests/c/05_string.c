#include <string>
using namespace std;
string greet(string name) { return "Hi, " + name + "!"; }
int main() {
    string s = "hello";
    string t = s;
    t[0] = 'H';
    s += " world";
    cout << s << " | " << t << " | " << s.length() << endl;
    cout << greet("Bob") << endl;
    string u = s.substr(6, 3);
    cout << u << " " << s.find("wor") << " " << s.find('z') << endl;
    if (s.find("xyz") == string::npos) cout << "npos ok" << endl;
    s.insert(5, ",");
    s.erase(0, 1);
    cout << s << endl;
    string n = to_string(123) + "/" + to_string(-45);
    cout << n << " " << stoi("77") + 1 << endl;
    string c;
    for (int i = 0; i < 5; i++) c.push_back('a' + i);
    cout << c << " " << c.back() << c.front() << endl;
    cout << (s < t) << (s == s) << ("abc" == string("abc")) << endl;
    printf("[%s] [%8s] [%-4s]\n", c, "pad", "x");
    string e;
    cout << e.empty() << c.empty() << endl;
    cout << c[10] << endl;
    return 0;
}
