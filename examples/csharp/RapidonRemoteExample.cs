// RAPIDON via stock Selenium RemoteWebDriver (C# / .NET).
//
// No RAPIDON C# package exists or is needed: rapidon-driver speaks
// W3C WebDriver, so the ordinary Selenium client connects directly.
// Start the driver first (see ../README.md), then:
//   RAPIDON_DRIVER_URL=http://127.0.0.1:4444 \
//   RAPIDON_EXAMPLE_URL=http://127.0.0.1:8931/ \
//   dotnet run --project examples/csharp
//
// The driver accepts browserName "chrome" as a routing alias for
// stock ChromeOptions and answers browserName "rapidon" -- it never
// claims to be Chrome.
using System;
using OpenQA.Selenium;
using OpenQA.Selenium.Chrome;
using OpenQA.Selenium.Remote;

internal static class RapidonRemoteExample
{
    private static void Main()
    {
        string driverUrl = Environment.GetEnvironmentVariable("RAPIDON_DRIVER_URL")
            ?? "http://127.0.0.1:4444";
        string targetUrl = Environment.GetEnvironmentVariable("RAPIDON_EXAMPLE_URL")
            ?? "http://127.0.0.1:8931/";

        var options = new ChromeOptions();
        using IWebDriver driver = new RemoteWebDriver(new Uri(driverUrl), options);
        try
        {
            driver.Navigate().GoToUrl(targetUrl);
            Console.WriteLine($"title: {driver.Title}");
            Console.WriteLine(
                $"heading: {driver.FindElement(By.TagName("h1")).Text}");
        }
        finally
        {
            driver.Quit();
        }
    }
}
