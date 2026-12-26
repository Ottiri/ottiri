// Config plugin: Artifacts are shown from a server inside the app, at http://127.0.0.1. Android
// refuses http unless the app says where it may be used: on this phone only. A debug build also
// loads its JavaScript over http, from any computer.
const { AndroidConfig, withAndroidManifest, withDangerousMod } = require('expo/config-plugins');
const fs = require('node:fs');
const path = require('node:path');

const XML = `<?xml version="1.0" encoding="utf-8"?>
<network-security-config>
    <base-config cleartextTrafficPermitted="false" />
    <domain-config cleartextTrafficPermitted="true">
        <domain includeSubdomains="false">127.0.0.1</domain>
    </domain-config>
</network-security-config>
`;

const DEBUG_XML = `<?xml version="1.0" encoding="utf-8"?>
<network-security-config>
    <base-config cleartextTrafficPermitted="true" />
</network-security-config>
`;

module.exports = function withLoopbackPages(config) {
  const named = withAndroidManifest(config, (c) => {
    const app = AndroidConfig.Manifest.getMainApplicationOrThrow(c.modResults);
    app.$['android:networkSecurityConfig'] = '@xml/network_security_config';
    return c;
  });
  return withDangerousMod(named, ['android', (c) => {
    for (const [build, xml] of [['main', XML], ['debug', DEBUG_XML]]) {
      const dir = path.join(c.modRequest.platformProjectRoot, 'app/src', build, 'res/xml');
      fs.mkdirSync(dir, { recursive: true });
      fs.writeFileSync(path.join(dir, 'network_security_config.xml'), xml);
    }
    return c;
  }]);
};
