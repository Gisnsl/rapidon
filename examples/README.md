# RAPIDON client examples (Java / C# / JavaScript / Ruby)

No RAPIDON package exists for these languages, by decision (see
`docs/PUBLISHING.md`, "Client languages"): `rapidon-driver` speaks
W3C WebDriver, so each language's stock Selenium `RemoteWebDriver`
connects directly. These examples are that connection, nothing
more: navigate, print title + first heading, quit.

## Run

Start the driver and a target page first:

```bash
./target/release-dist/rapidon-driver --port 4444 --allow-private-network &
python3 tests/testserver/server.py --port 8931 &
```

Then, per language (defaults already point at the two commands
above; override with `RAPIDON_DRIVER_URL` / `RAPIDON_EXAMPLE_URL`):

```bash
cd examples/java       && gradle run
cd examples/csharp     && dotnet run
cd examples/javascript && npm install && node rapidon-remote-example.js
cd examples/ruby       && bundle install && bundle exec ruby rapidon_remote_example.rb
```

Expected output against the test server:

```
title: RAPIDON Test Index
heading: RAPIDON Test Server
```

Stock Chrome options are used in every example: the driver accepts
`browserName: "chrome"` as a routing alias and answers
`browserName: "rapidon"` — it never claims to be Chrome. RAPIDON
extension capabilities (`rapidon:options`, …) can be set through
the same options object in each language.

## Verification status (2026-12-27, this workspace)

| Example | Status |
|---|---|
| JavaScript | **Run for real**: Node 24.22.1 + `selenium-webdriver` 4.55.0 against `rapidon-driver` + `tests/testserver`; exit 0, output exactly as above. |
| Java | **Compiled, not run to completion**: `javac` (Temurin 17.0.21.1) against the official `selenium-java` 4.55.0 jars succeeds; at runtime the sandbox network policy (`other_tcp` = Deny) intercepts the JVM's direct TCP even to `127.0.0.1`, so session creation never reached the driver. The `gradle run` form additionally could not be exercised here (Gradle daemon dies in this VM). Syntax follows the Selenium documentation's Remote WebDriver example. |
| C# | **Compiled and started, blocked by sandbox network policy** (round 100%, 2026-12-27): .NET SDK 8.0.134 installed, `dotnet run` restored Selenium.WebDriver from NuGet and compiled cleanly; at runtime the sandbox policy (`other_tcp` = Deny) intercepts the dotnet process's direct TCP even to `127.0.0.1`/`localhost` (proxy env unset, same result), so session creation never reached the driver — the same interception the Java example hits. Needs an environment with direct loopback TCP for dotnet, or `other_tcp` set to Ask. |
| Ruby | **Run for real** (round 100%, 2026-12-27): Ruby 3.2.3 + `selenium-webdriver` 4.44.0 (`bundle install` from rubygems) against `rapidon-driver` + `tests/testserver`; exit 0, output exactly as above (`title: RAPIDON Test Index`, `heading: RAPIDON Test Server`). |
