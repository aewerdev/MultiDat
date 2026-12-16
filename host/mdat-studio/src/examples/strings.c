// Split a string into words and sort them with vector<string>.
vector<string> split(string s) {
    vector<string> words;
    string cur;
    for (int i = 0; i < s.size(); i++) {
        if (s[i] == ' ') {
            if (!cur.empty()) words.push_back(cur);
            cur.clear();
        } else {
            cur += s[i];
        }
    }
    if (!cur.empty()) words.push_back(cur);
    return words;
}

int main() {
    vector<string> w = split("cat hedgehog  watermelon banana apple");
    sort(w);
    for (int i = 0; i < w.size(); i++) cout << i + 1 << ". " << w[i] << endl;
    string joined;
    for (int i = 0; i < w.size(); i++) joined += (i ? "," : "") + w[i];
    cout << joined << " (" << joined.length() << " bytes)" << endl;
    return 0;
}
