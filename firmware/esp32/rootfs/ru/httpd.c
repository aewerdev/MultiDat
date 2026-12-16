// httpd.c — веб-сервер MultiDat: карточка проекта и форма обратной связи.
// Отзывы с формы печатаются здесь, в консоли платы.
//
//   sudo rcc httpd.c -r          порт 80 (нужен root)
//   rcc httpd.c -r 8080          любой порт от 1024 — без root
//
// Остановить: ^C.
#include <mtools.h>

int served = 0;
int feedbacks = 0;

int hexval(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

// application/x-www-form-urlencoded → текст.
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

// Значение поля key из тела формы "a=1&b=2".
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

// Текст → безопасный для HTML.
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

// Строка без переводов строк и с ограниченной длиной — для консоли.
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
    if (d > 0) r += to_string(d) + " д ";
    if (d > 0 || h > 0) r += to_string(h) + " ч ";
    r += to_string(m) + " мин";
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
    string s = "<!DOCTYPE html><html lang=\"ru\"><head><meta charset=\"utf-8\">";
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
    return "<p class=\"foot\">Страницу отдаёт httpd.c — программа на RCC, скомпилированная на самой плате. Запросов обслужено: " + to_string(served) + ".</p></div></body></html>";
}

string row(string k, string v) {
    return "<tr><td>" + k + "</td><td>" + v + "</td></tr>";
}

string indexPage() {
    string s = head("MultiDat");
    s += "<h1>MultiDat</h1><p class=\"sub\">UNIX-подобная прошивка для микроконтроллеров, написанная на Rust</p>";
    s += "<span class=\"tag\">ядро в духе 4.4BSD</span><span class=\"tag\">RCC — компилятор C на плате</span>";
    s += "<span class=\"tag\">Wi-Fi + TCP/IP</span><span class=\"tag\">sh, vi, sudo</span>";
    s += "<h2>Плата</h2><table>";
    s += row("Узел", esc(hostname()));
    s += row("Чип", "ESP32, Xtensa LX6, 240 МГц");
    s += row("Адрес", esc(wifiIP()));
    s += row("Сеть Wi-Fi", esc(wifiSSID()) + " (" + to_string(wifiRSSI()) + " дБм)");
    s += row("Работает", uptimeText());
    s += "</table>";
    s += "<h2>Что внутри</h2><table>";
    s += row("Планировщик", "4BSD, вытесняющий, hz = 200");
    s += row("Программы", "4 слота: Rust или C, компоновка при установке");
    s += row("Сеть", "esp-radio + smoltcp: DHCP, DNS, TCP, ping");
    s += row("Исходники", "<a href=\"https://github.com/aewerdev/MultiDat\">github.com/aewerdev/MultiDat</a>");
    s += "</table>";
    s += "<h2>Обратная связь</h2>";
    s += "<form method=\"post\" action=\"/feedback\">";
    s += "<input name=\"name\" maxlength=\"60\" placeholder=\"Имя\" required>";
    s += "<textarea name=\"msg\" rows=\"4\" maxlength=\"600\" placeholder=\"Сообщение — оно появится в консоли платы\" required></textarea>";
    s += "<button type=\"submit\">Отправить</button></form>";
    s += foot();
    return s;
}

string thanksPage(string name) {
    string s = head("Спасибо — MultiDat");
    s += "<h1 class=\"ok\">Спасибо, " + esc(name) + "!</h1>";
    s += "<p>Сообщение №" + to_string(feedbacks) + " доставлено в консоль платы.</p>";
    s += "<p><a href=\"/\">← К карточке проекта</a></p>";
    s += foot();
    return s;
}

// Значение заголовка (без учёта регистра имени) или "".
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
    // Заголовки — до пустой строки (не больше 4 КБ).
    string req = "";
    while (req.find("\r\n\r\n") == string::npos && req.size() < 4096) {
        string part = tcpRecv(c);
        if (part.size() == 0) return;
        req += part;
    }
    int hend = req.find("\r\n\r\n");
    if (hend == string::npos) {
        reply(c, "431 Request Header Fields Too Large", "text/plain", "Слишком большой запрос\n");
        return;
    }
    int sp1 = req.find(' ');
    int sp2 = req.find(' ', sp1 + 1);
    if (sp1 == string::npos || sp2 == string::npos) {
        reply(c, "400 Bad Request", "text/plain", "Непонятный запрос\n");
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
            reply(c, "413 Payload Too Large", "text/plain", "Слишком длинное сообщение\n");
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
            reply(c, "400 Bad Request", "text/plain", "Заполните имя и сообщение\n");
            return;
        }
        feedbacks++;
        cout << "──── отзыв №" << feedbacks << " от " << name << " (" << peer << ") ────" << endl;
        cout << msg << endl;
        cout << "────" << endl;
        reply(c, "200 OK", "text/html", thanksPage(name));
    } else if (path == "/favicon.ico") {
        reply(c, "404 Not Found", "text/plain", "");
    } else {
        reply(c, "404 Not Found", "text/html", head("404") + "<h1>404</h1><p>Нет такой страницы: " + esc(path) + "</p><p><a href=\"/\">На главную</a></p>" + foot());
    }
}

int main() {
    int port = 80;
    string a = args();
    if (a.size() > 0) port = stoi(a);
    int s = tcpListen(port);
    if (s < 0) {
        if (s == -13) cout << "httpd: порт " << port << " — только для root. Используйте exec httpd 8080 или sudo rcc httpd.c -r" << endl;
        else if (s == -50) cout << "httpd: сеть не поднята — sudo wli wifi connect \"сеть\" --pwd" << endl;
        else cout << "httpd: не удалось открыть порт " << port << ": ошибка " << -s << endl;
        return 1;
    }
    if (!wifiConnected()) {
        cout << "httpd: Wi-Fi не подключён — страница будет недоступна, пока нет сети" << endl;
    }
    cout << "httpd: http://" << wifiIP();
    if (port != 80) cout << ":" << port;
    cout << "/  (^C — остановить)" << endl;
    while (true) {
        int c = tcpAccept(s);
        if (c < 0) continue;
        handle(c);
        tcpClose(c);
    }
    return 0;
}
