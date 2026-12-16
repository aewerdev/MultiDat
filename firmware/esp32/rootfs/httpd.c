// MultiDat web server and feedback form.
// Form submissions appear on the board console.
//
//    sudo rcc httpd.c -r          port 80 (requires root)
//    rcc httpd.c -r 8080          unprivileged port
//
// Press Ctrl+C to stop.
#include <mtools.h>

int served = 0;
int feedbacks = 0;

int hexval(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

// Decode application/x-www-form-urlencoded text.
string urldecode(string s) {
    string r = "";
    int i = 0;
    while (i < s.size()) {
        char c = s[i];
        if (c == '+') {
            r.push_back(' ');
        } else if (c == '%' && i + 2 < s.size() && hexval(s[i + 1]) >= 0 && hexval(s[i + 2]) >= 0) {
            r.push_back(hexval(s[i + 1]) * 16 + hexval(s[i + 2]));
            i += 2;
        } else {
            r.push_back(c);
        }
        i++;
    }
    return r;
}

// Look up a field in a form body such as a=1&b=2.
string field(string body, string key) {
    string k = key + "=";
    int from = 0;
    while (true) {
        int i = body.find(k, from);
        if (i == string::npos) return "";
        if (i == 0 || body[i - 1] == '&') {
            int e = body.find('&', i);
            if (e == string::npos) e = body.size();
            int st = i + k.size();
            return urldecode(body.substr(st, e - st));
        }
        from = i + 1;
    }
    return "";
}

// Escape text for HTML.
string esc(string s) {
    string r = "";
    for (int i = 0; i < s.size(); i++) {
        char c = s[i];
        if (c == '<') r += "&lt;";
        else if (c == '>') r += "&gt;";
        else if (c == '&') r += "&amp;";
        else if (c == '"') r += "&quot;";
        else r.push_back(c);
    }
    return r;
}

// Limit console output to one line of at most max bytes.
string oneline(string s, int max) {
    string r = "";
    for (int i = 0; i < s.size() && r.size() < max; i++) {
        char c = s[i];
        if (c == '\r') continue;
        if (c == '\n') r += " / ";
        else r.push_back(c);
    }
    return r;
}

string uptimeText() {
    int t = uptime();
    int d = t / 86400;
    int h = t % 86400 / 3600;
    int m = t % 3600 / 60;
    string r = "";
    if (d > 0) r += to_string(d) + " d ";
    if (d > 0 || h > 0) r += to_string(h) + " h ";
    r += to_string(m) + " min";
    return r;
}

void reply(int c, string status, string type, string body) {
    string h = "HTTP/1.0 " + status + "\r\n";
    h += "Content-Type: " + type + "; charset=utf-8\r\n";
    h += "Content-Length: " + to_string(body.size()) + "\r\n";
    h += "Server: MultiDat-httpd (RCC)\r\n";
    h += "Connection: close\r\n\r\n";
    tcpSend(c, h);
    tcpSend(c, body);
}

string head(string title) {
    string s = "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">";
    s += "<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">";
    s += "<title>" + title + "</title><style>";
    s += "body{font-family:-apple-system,system-ui,sans-serif;background:#16181d;color:#e6e6e6;margin:0;padding:24px}";
    s += ".card{max-width:620px;margin:0 auto;background:#20232b;border-radius:14px;padding:28px;box-shadow:0 6px 24px #0006}";
    s += "h1{margin:0 0 4px;font-size:28px}h2{font-size:18px;margin:26px 0 10px}";
    s += ".sub{color:#9aa0aa;margin:0 0 18px}.tag{display:inline-block;background:#2d6cdf33;color:#8fb4ff;";
    s += "border-radius:6px;padding:2px 8px;margin:2px;font-size:13px}";
    s += "table{border-collapse:collapse;width:100%}td{padding:5px 0;border-bottom:1px solid #2c3039}";
    s += "td:first-child{color:#9aa0aa;width:40%}a{color:#8fb4ff}";
    s += "input,textarea{width:100%;box-sizing:border-box;background:#16181d;color:#e6e6e6;border:1px solid #3a3f4b;";
    s += "border-radius:8px;padding:9px;font:inherit;margin:4px 0 10px}";
    s += "button{background:#2d6cdf;color:#fff;border:0;border-radius:8px;padding:10px 18px;font:inherit;cursor:pointer}";
    s += ".ok{color:#7ee08a}.foot{color:#6c727d;font-size:12px;margin-top:22px}";
    s += "</style></head><body><div class=\"card\">";
    return s;
}

string foot() {
    return "<p class=\"foot\">Served by httpd.c, compiled on this board with RCC. Requests served: " + to_string(served) + ".</p></div></body></html>";
}

string row(string k, string v) {
    return "<tr><td>" + k + "</td><td>" + v + "</td></tr>";
}

string indexPage() {
    string s = head("MultiDat");
    s += "<h1>MultiDat</h1><p class=\"sub\">UNIX-like firmware for microcontrollers, written in Rust</p>";
    s += "<span class=\"tag\">4.4BSD-style kernel</span><span class=\"tag\">On-board RCC C compiler</span>";
    s += "<span class=\"tag\">Wi-Fi + TCP/IP</span><span class=\"tag\">sh, vi, sudo</span>";
    s += "<h2>Board</h2><table>";
    s += row("Hostname", esc(hostname()));
    s += row("Chip", "ESP32, Xtensa LX6, 240 MHz");
    s += row("IP address", esc(wifiIP()));
    s += row("Wi-Fi network", esc(wifiSSID()) + " (" + to_string(wifiRSSI()) + " dBm)");
    s += row("Uptime", uptimeText());
    s += "</table>";
    s += "<h2>System</h2><table>";
    s += row("Scheduler", "Preemptive 4BSD, hz = 200");
    s += row("Programs", "4 slots for Rust or C, linked at install time");
    s += row("Networking", "esp-radio + smoltcp: DHCP, DNS, TCP, ping");
    s += row("Source code", "<a href=\"https://github.com/aewerdev/MultiDat\">github.com/aewerdev/MultiDat</a>");
    s += "</table>";
    s += "<h2>Feedback</h2>";
    s += "<form method=\"post\" action=\"/feedback\">";
    s += "<input name=\"name\" maxlength=\"60\" placeholder=\"Name\" required>";
    s += "<textarea name=\"msg\" rows=\"4\" maxlength=\"600\" placeholder=\"Message for the board console\" required></textarea>";
    s += "<button type=\"submit\">Send</button></form>";
    s += foot();
    return s;
}

string thanksPage(string name) {
    string s = head("Thank you — MultiDat");
    s += "<h1 class=\"ok\">Thank you, " + esc(name) + "!</h1>";
    s += "<p>Message #" + to_string(feedbacks) + " was delivered to the board console.</p>";
    s += "<p><a href=\"/\">← Back to MultiDat</a></p>";
    s += foot();
    return s;
}

// Look up a header by name, ignoring case.
string header(string req, string name) {
    string low = "";
    for (int i = 0; i < req.size(); i++) {
        char c = req[i];
        if (c >= 'A' && c <= 'Z') c = c + 32;
        low.push_back(c);
    }
    int i = low.find("\n" + name + ":");
    if (i == string::npos) return "";
    int st = i + name.size() + 2;
    int e = req.find('\r', st);
    if (e == string::npos) e = req.find('\n', st);
    if (e == string::npos) e = req.size();
    string v = req.substr(st, e - st);
    while (v.size() > 0 && v[0] == ' ') v.erase(0, 1);
    return v;
}

void handle(int c) {
    // Read up to 4 KiB of headers, ending at the first empty line.
    string req = "";
    while (req.find("\r\n\r\n") == string::npos && req.size() < 4096) {
        string part = tcpRecv(c);
        if (part.size() == 0) return;
        req += part;
    }
    int hend = req.find("\r\n\r\n");
    if (hend == string::npos) {
        reply(c, "431 Request Header Fields Too Large", "text/plain", "Request too large\n");
        return;
    }
    int sp1 = req.find(' ');
    int sp2 = req.find(' ', sp1 + 1);
    if (sp1 == string::npos || sp2 == string::npos) {
        reply(c, "400 Bad Request", "text/plain", "Bad request\n");
        return;
    }
    string method = req.substr(0, sp1);
    string path = req.substr(sp1 + 1, sp2 - sp1 - 1);
    string peer = tcpPeer(c);
    served++;
    cout << "httpd: " << peer << " " << method << " " << path << endl;

    if (method == "GET" && (path == "/" || path == "/index.html")) {
        reply(c, "200 OK", "text/html", indexPage());
    } else if (method == "POST" && path == "/feedback") {
        string body = req.substr(hend + 4, req.size() - hend - 4);
        string cl = header(req, "content-length");
        int need = 0;
        if (cl.size() > 0) need = stoi(cl);
        if (need > 2048) {
            reply(c, "413 Payload Too Large", "text/plain", "Message too long\n");
            return;
        }
        while (body.size() < need) {
            string part = tcpRecv(c);
            if (part.size() == 0) break;
            body += part;
        }
        string name = oneline(field(body, "name"), 60);
        string msg = oneline(field(body, "msg"), 600);
        if (name.size() == 0 || msg.size() == 0) {
            reply(c, "400 Bad Request", "text/plain", "Please enter your name and message\n");
            return;
        }
        feedbacks++;
        cout << "──── feedback #" << feedbacks << " from " << name << " (" << peer << ") ────" << endl;
        cout << msg << endl;
        cout << "────" << endl;
        reply(c, "200 OK", "text/html", thanksPage(name));
    } else if (path == "/favicon.ico") {
        reply(c, "404 Not Found", "text/plain", "");
    } else {
        reply(c, "404 Not Found", "text/html", head("404") + "<h1>404</h1><p>Page not found: " + esc(path) + "</p><p><a href=\"/\">Home</a></p>" + foot());
    }
}

int main() {
    int port = 80;
    string a = args();
    if (a.size() > 0) port = stoi(a);
    int s = tcpListen(port);
    if (s < 0) {
        if (s == -13) cout << "httpd: port " << port << " requires root. Use exec httpd 8080 or sudo rcc httpd.c -r" << endl;
        else if (s == -50) cout << "httpd: network down. Run sudo wli wifi connect \"SSID\" --pwd" << endl;
        else cout << "httpd: cannot open port " << port << ": error " << -s << endl;
        return 1;
    }
    if (!wifiConnected()) {
        cout << "httpd: Wi-Fi is disconnected. The page will be unavailable until you connect." << endl;
    }
    cout << "httpd: http://" << wifiIP();
    if (port != 80) cout << ":" << port;
    cout << "/  (press Ctrl+C to stop)" << endl;
    while (true) {
        int c = tcpAccept(s);
        if (c < 0) continue;
        handle(c);
        tcpClose(c);
    }
    return 0;
}
