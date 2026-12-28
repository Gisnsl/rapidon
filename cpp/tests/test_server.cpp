// test_server.cpp — tiny real HTTP/1.1 test server (POSIX sockets,
// thread per connection) implementing just the endpoints the C/C++
// tests use, with the same shapes as tests/testserver/server.py:
//   GET  /health                    {"ok":true,"service":"rapidon-testserver"}
//   GET  /headers                   echoes request headers as JSON
//   POST /api/echo                  echoes method + JSON body + content-type
//   GET  /status/<code>             responds with that status
//   GET  /set-cookie?name=&value=   sets a cookie
//   GET  /cookies                   echoes received cookies
//   GET  /slow?seconds=N            sleeps, then 200
// It exists so the C++ tests run standalone even where the Python
// test server cannot (e.g. a Python without its full stdlib).
// Usage: rapidon_test_server [port]   (default 8937, binds 127.0.0.1)
#include <arpa/inet.h>
#include <netinet/in.h>
#include <sys/socket.h>
#include <unistd.h>

#include <algorithm>
#include <cctype>
#include <chrono>
#include <cstdlib>
#include <cstring>
#include <iostream>
#include <map>
#include <string>
#include <thread>
#include <utility>
#include <vector>

namespace {

std::string lower(std::string s) {
    std::transform(s.begin(), s.end(), s.begin(),
                   [](unsigned char c) { return std::tolower(c); });
    return s;
}

std::string trim(const std::string& s) {
    const auto b = s.find_first_not_of(" \t\r\n");
    if (b == std::string::npos) return "";
    const auto e = s.find_last_not_of(" \t\r\n");
    return s.substr(b, e - b + 1);
}

std::string json_escape(const std::string& s) {
    std::string out;
    for (char c : s) {
        switch (c) {
            case '"': out += "\\\""; break;
            case '\\': out += "\\\\"; break;
            case '\n': out += "\\n"; break;
            case '\r': out += "\\r"; break;
            case '\t': out += "\\t"; break;
            default:
                if (static_cast<unsigned char>(c) < 0x20) {
                    char buf[8];
                    std::snprintf(buf, sizeof buf, "\\u%04x", c);
                    out += buf;
                } else {
                    out += c;
                }
        }
    }
    return out;
}

std::map<std::string, std::string> parse_query(const std::string& q) {
    std::map<std::string, std::string> out;
    std::size_t pos = 0;
    while (pos < q.size()) {
        const auto amp = q.find('&', pos);
        const std::string pair = q.substr(pos, amp == std::string::npos
                                                   ? std::string::npos
                                                   : amp - pos);
        const auto eq = pair.find('=');
        if (eq != std::string::npos) out[pair.substr(0, eq)] = pair.substr(eq + 1);
        if (amp == std::string::npos) break;
        pos = amp + 1;
    }
    return out;
}

struct Request {
    std::string method;
    std::string path;
    std::map<std::string, std::string> query;
    std::vector<std::pair<std::string, std::string>> headers; // as sent
    std::string body;

    std::string header(const std::string& name) const {
        for (const auto& [k, v] : headers)
            if (lower(k) == lower(name)) return v;
        return "";
    }
};

bool read_request(int fd, Request& req) {
    std::string data;
    char buf[8192];
    std::size_t header_end = std::string::npos;
    while ((header_end = data.find("\r\n\r\n")) == std::string::npos) {
        const ssize_t n = ::recv(fd, buf, sizeof buf, 0);
        if (n <= 0) return false;
        data.append(buf, static_cast<std::size_t>(n));
        if (data.size() > 1 << 20) return false;
    }
    const std::string head = data.substr(0, header_end);
    std::string rest = data.substr(header_end + 4);

    std::size_t line_end = head.find("\r\n");
    const std::string line = head.substr(0, line_end);
    const auto sp1 = line.find(' ');
    const auto sp2 = line.find(' ', sp1 + 1);
    if (sp1 == std::string::npos || sp2 == std::string::npos) return false;
    req.method = line.substr(0, sp1);
    const std::string target = line.substr(sp1 + 1, sp2 - sp1 - 1);
    const auto q = target.find('?');
    req.path = target.substr(0, q);
    if (q != std::string::npos) req.query = parse_query(target.substr(q + 1));

    std::size_t pos = line_end + 2;
    while (pos < head.size()) {
        const auto eol = head.find("\r\n", pos);
        const std::string h = head.substr(
            pos, eol == std::string::npos ? std::string::npos : eol - pos);
        const auto colon = h.find(':');
        if (colon != std::string::npos)
            req.headers.emplace_back(trim(h.substr(0, colon)),
                                     trim(h.substr(colon + 1)));
        if (eol == std::string::npos) break;
        pos = eol + 2;
    }

    std::size_t want = 0;
    const std::string cl = req.header("content-length");
    if (!cl.empty()) want = static_cast<std::size_t>(std::strtoul(cl.c_str(), nullptr, 10));
    while (rest.size() < want) {
        const ssize_t n = ::recv(fd, buf, sizeof buf, 0);
        if (n <= 0) break;
        rest.append(buf, static_cast<std::size_t>(n));
    }
    req.body = rest.substr(0, want);
    return true;
}

void respond(int fd, int status, const std::string& body,
             const std::vector<std::pair<std::string, std::string>>& extra = {}) {
    static const std::map<int, const char*> reasons = {
        {200, "OK"}, {201, "Created"}, {301, "Moved Permanently"},
        {302, "Found"}, {400, "Bad Request"}, {401, "Unauthorized"},
        {403, "Forbidden"}, {404, "Not Found"}, {500, "Internal Server Error"}};
    const auto it = reasons.find(status);
    std::string out = "HTTP/1.1 " + std::to_string(status) + " " +
                      (it == reasons.end() ? "Status" : it->second) + "\r\n" +
                      "Content-Type: application/json\r\n" +
                      "Content-Length: " + std::to_string(body.size()) + "\r\n";
    for (const auto& [k, v] : extra) out += k + ": " + v + "\r\n";
    out += "Connection: close\r\n\r\n" + body;
    std::size_t sent = 0;
    while (sent < out.size()) {
        const ssize_t n = ::send(fd, out.data() + sent, out.size() - sent, 0);
        if (n <= 0) break;
        sent += static_cast<std::size_t>(n);
    }
}

void handle(int fd) {
    Request req;
    if (read_request(fd, req)) {
        if (req.path == "/health") {
            respond(fd, 200, R"({"ok":true,"service":"rapidon-testserver"})");
        } else if (req.path == "/headers") {
            std::string body = "{\"headers\":{";
            bool first = true;
            for (const auto& [k, v] : req.headers) {
                if (!first) body += ",";
                first = false;
                body += "\"" + json_escape(k) + "\":\"" + json_escape(v) + "\"";
            }
            body += "}}";
            respond(fd, 200, body);
        } else if (req.path == "/api/echo") {
            std::string payload = req.body.empty() ? "null" : req.body;
            // Only embed raw when it looks like JSON; else quote it.
            if (!payload.empty() && payload.front() != '{' && payload.front() != '[' &&
                payload != "null")
                payload = "\"" + json_escape(payload) + "\"";
            respond(fd, 200,
                    "{\"method\":\"" + req.method + "\",\"json\":" + payload +
                        ",\"content_type\":\"" +
                        json_escape(req.header("content-type")) + "\"}");
        } else if (req.path.rfind("/status/", 0) == 0) {
            const int code = std::atoi(req.path.c_str() + 8);
            respond(fd, code > 0 ? code : 400,
                    "{\"status\":" + std::to_string(code) + "}");
        } else if (req.path == "/set-cookie") {
            const std::string name = req.query.count("name") ? req.query["name"] : "test_cookie";
            const std::string value = req.query.count("value") ? req.query["value"] : "test_value";
            respond(fd, 200,
                    "{\"set\":\"" + json_escape(name) + "\",\"value\":\"" +
                        json_escape(value) + "\"}",
                    {{"Set-Cookie", name + "=" + value + "; Path=/"}});
        } else if (req.path == "/cookies") {
            respond(fd, 200,
                    "{\"cookies\":\"" + json_escape(req.header("cookie")) + "\"}");
        } else if (req.path == "/slow") {
            double seconds = req.query.count("seconds")
                                 ? std::atof(req.query["seconds"].c_str())
                                 : 2.0;
            seconds = std::clamp(seconds, 0.0, 10.0);
            std::this_thread::sleep_for(
                std::chrono::milliseconds(static_cast<long long>(seconds * 1000)));
            respond(fd, 200, "{\"slow\":true}");
        } else {
            respond(fd, 404, "{\"error\":\"not found\",\"path\":\"" +
                                 json_escape(req.path) + "\"}");
        }
    }
    ::close(fd);
}

} // namespace

int main(int argc, char** argv) {
    const int port = argc > 1 ? std::atoi(argv[1]) : 8937;
    const int listener = ::socket(AF_INET, SOCK_STREAM, 0);
    if (listener < 0) { std::perror("socket"); return 1; }
    int one = 1;
    ::setsockopt(listener, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
    sockaddr_in addr{};
    addr.sin_family = AF_INET;
    addr.sin_port = htons(static_cast<std::uint16_t>(port));
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    if (::bind(listener, reinterpret_cast<sockaddr*>(&addr), sizeof addr) < 0) {
        std::perror("bind");
        return 1;
    }
    if (::listen(listener, 64) < 0) { std::perror("listen"); return 1; }
    std::cout << "rapidon_test_server listening on 127.0.0.1:" << port << '\n'
              << std::flush;
    for (;;) {
        const int fd = ::accept(listener, nullptr, nullptr);
        if (fd < 0) continue;
        std::thread(handle, fd).detach();
    }
}
