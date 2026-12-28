// RAPIDON via stock Selenium RemoteWebDriver (Java).
//
// No RAPIDON Java package exists or is needed: rapidon-driver speaks
// W3C WebDriver, so the ordinary Selenium client connects directly.
// Start the driver first (see ../README.md), then:
//   RAPIDON_DRIVER_URL=http://127.0.0.1:4444 \
//   RAPIDON_EXAMPLE_URL=http://127.0.0.1:8931/ \
//   java -cp selenium-java.jar:. RapidonRemoteExample
// (or use the Gradle build in this directory: `gradle run`)
//
// The driver accepts browserName "chrome" as a routing alias for
// stock ChromeOptions and answers browserName "rapidon" -- it never
// claims to be Chrome.
import java.net.URI;
import org.openqa.selenium.By;
import org.openqa.selenium.WebDriver;
import org.openqa.selenium.chrome.ChromeOptions;
import org.openqa.selenium.remote.RemoteWebDriver;

public class RapidonRemoteExample {
    public static void main(String[] args) throws Exception {
        String driverUrl = System.getenv()
                .getOrDefault("RAPIDON_DRIVER_URL", "http://127.0.0.1:4444");
        String targetUrl = System.getenv()
                .getOrDefault("RAPIDON_EXAMPLE_URL", "http://127.0.0.1:8931/");

        ChromeOptions options = new ChromeOptions();
        WebDriver driver = new RemoteWebDriver(
                URI.create(driverUrl).toURL(), options);
        try {
            driver.get(targetUrl);
            System.out.println("title: " + driver.getTitle());
            System.out.println("heading: "
                    + driver.findElement(By.tagName("h1")).getText());
        } finally {
            driver.quit();
        }
    }
}
