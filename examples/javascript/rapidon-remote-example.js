'use strict';
// RAPIDON via stock selenium-webdriver Remote (JavaScript / Node.js).
//
// No RAPIDON JS package exists or is needed: rapidon-driver speaks
// W3C WebDriver, so the ordinary Selenium client connects directly.
// Start the driver first (see ../README.md), then:
//   npm install        (in this directory)
//   RAPIDON_DRIVER_URL=http://127.0.0.1:4444 \
//   RAPIDON_EXAMPLE_URL=http://127.0.0.1:8931/ \
//   node rapidon-remote-example.js
//
// The driver accepts browserName "chrome" as a routing alias for
// stock Chrome options and answers browserName "rapidon" -- it never
// claims to be Chrome.
const { Builder, Browser, By } = require('selenium-webdriver');
const chrome = require('selenium-webdriver/chrome');

async function main() {
  const driverUrl =
    process.env.RAPIDON_DRIVER_URL || 'http://127.0.0.1:4444';
  const targetUrl =
    process.env.RAPIDON_EXAMPLE_URL || 'http://127.0.0.1:8931/';

  const driver = await new Builder()
    .forBrowser(Browser.CHROME)
    .setChromeOptions(new chrome.Options())
    .usingServer(driverUrl)
    .build();
  try {
    await driver.get(targetUrl);
    console.log('title:', await driver.getTitle());
    console.log(
      'heading:', await driver.findElement(By.tagName('h1')).getText());
  } finally {
    await driver.quit();
  }
}

main().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
