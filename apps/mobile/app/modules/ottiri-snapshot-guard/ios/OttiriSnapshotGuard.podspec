require 'json'

package = JSON.parse(File.read(File.join(__dir__, '..', 'package.json')))

Pod::Spec.new do |s|
  s.name           = 'OttiriSnapshotGuard'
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

  s.source_files = "**/*.{h,m,swift}"
  s.pod_target_xcconfig = {
    'DEFINES_MODULE' => 'YES',
    'SWIFT_COMPILATION_MODE' => 'wholemodule'
  }
end
