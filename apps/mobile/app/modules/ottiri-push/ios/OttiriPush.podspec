require 'json'

package = JSON.parse(File.read(File.join(__dir__, '..', 'package.json')))

Pod::Spec.new do |s|
  s.name           = 'OttiriPush'
  s.version        = package['version']
  s.summary        = package['description']
  s.description    = package['description']
  s.license        = 'AGPL-3.0-only'
  s.author         = 'ottiri'
  s.homepage       = 'https://github.com/Ottiri/ottiri'
  s.platforms      = { :ios => '16.4' }
  s.swift_version  = '5.9'
  s.source         = { git: 'https://github.com/Ottiri/ottiri.git' }
  s.static_framework = true

  s.dependency 'ExpoModulesCore'

  # The app side only: the Notification Service Extension's sources (../ios-nse) are copied
  # into its own target by plugins/withOttiriPush.js.
  s.source_files = "*.swift"
  s.pod_target_xcconfig = {
    'DEFINES_MODULE' => 'YES',
    'SWIFT_COMPILATION_MODE' => 'wholemodule'
  }
end
