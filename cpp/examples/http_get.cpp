// http_get — minimal RAPIDON C++ example.
// Usage: rapidon_http_get [url]   (default http://127.0.0.1:8931/health)
#include <iostream>
#include <string>

#include "rapidon/rapidon.hpp"

int main(int argc, char** argv) {
    const std::string url = argc > 1 ? argv[1] : "http://127.0.0.1:8931/health";
    try {
        rapidon::Client client;
        auto resp = client.get(url);
        std::cout << resp.http_version() << ' ' << resp.status() << ' '
                  << resp.url() << '\n';
        for (const auto& [name, value] : resp.headers()) {
            std::cout << name << ": " << value << '\n';
        }
        std::cout << '\n' << resp.text() << '\n';
        return resp.ok() ? 0 : 1;
    } catch (const rapidon::Error& e) {
        std::cerr << "rapidon error " << rapidon_status_string(e.code()) << ": "
                  << e.what() << '\n';
        return 2;
    }
}
