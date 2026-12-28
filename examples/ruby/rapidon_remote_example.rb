# frozen_string_literal: true

# RAPIDON via stock Selenium Remote (Ruby).
#
# No RAPIDON Ruby gem exists or is needed: rapidon-driver speaks
# W3C WebDriver, so the ordinary Selenium client connects directly.
# Start the driver first (see ../README.md), then:
#   bundle install     (in this directory)
#   RAPIDON_DRIVER_URL=http://127.0.0.1:4444 \
#   RAPIDON_EXAMPLE_URL=http://127.0.0.1:8931/ \
#   bundle exec ruby rapidon_remote_example.rb
#
# The driver accepts browserName "chrome" as a routing alias for
# stock Chrome options and answers browserName "rapidon" -- it never
# claims to be Chrome.
require 'selenium-webdriver'

driver_url = ENV.fetch('RAPIDON_DRIVER_URL', 'http://127.0.0.1:4444')
target_url = ENV.fetch('RAPIDON_EXAMPLE_URL', 'http://127.0.0.1:8931/')

options = Selenium::WebDriver::Options.chrome
driver = Selenium::WebDriver.for(:remote, url: driver_url, options: options)
begin
  driver.navigate.to(target_url)
  puts "title: #{driver.title}"
  puts "heading: #{driver.find_element(tag_name: 'h1').text}"
ensure
  driver.quit
end
