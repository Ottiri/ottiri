// A structural check of the native snapshot guard (modules/ottiri-snapshot-guard). It has no
// JS, so these tests read its sources: they guard the SDK check, the debug-build exception and the
// iOS notifications, not runtime behaviour.
import * as fs from 'fs';
import * as path from 'path';

const MODULE = path.join(__dirname, '..', '..', 'modules', 'ottiri-snapshot-guard');
const KOTLIN = path.join(MODULE, 'android', 'src', 'main', 'java', 'com', 'ottiri', 'app', 'snapshot');

function read(...parts: string[]): string {
  return fs.readFileSync(path.join(...parts), 'utf8');
}

/** Code without comments, so a comment naming an API cannot satisfy or break a check. */
function code(src: string): string {
  return src.replace(/\/\*[\s\S]*?\*\//g, '').replace(/(^|\s)\/\/.*$/gm, '$1');
}

describe('snapshot guard (structural check)', () => {
  it('is an Expo module for both platforms with the iOS app delegate subscriber', () => {
    const config = JSON.parse(read(MODULE, 'expo-module.config.json'));
    expect(config.platforms).toEqual(expect.arrayContaining(['apple', 'android']));
    expect(config.apple.appDelegateSubscribers).toEqual(['SnapshotGuardAppDelegateSubscriber']);
  });

  it('turns the recents screenshot off on Android 13+ and never back on', () => {
    const src = code(read(KOTLIN, 'SnapshotGuard.kt'));
    expect(src).toMatch(
      /if \(Build\.VERSION\.SDK_INT >= Build\.VERSION_CODES\.TIRAMISU\) \{\s*activity\.setRecentsScreenshotEnabled\(false\)\s*\}/,
    );
    expect(src).not.toMatch(/setRecentsScreenshotEnabled\(true\)/);
    expect(src).not.toMatch(/clearFlags/);
  });

  it('sets FLAG_SECURE only below Android 13 and only in non-debuggable builds', () => {
    const src = code(read(KOTLIN, 'SnapshotGuard.kt'));
    const elseBranch = src.match(/\} else if \(([^)]*FLAG_DEBUGGABLE[^)]*)\) \{([^}]*)\}/);
    expect(elseBranch).not.toBeNull();
    expect(elseBranch![1]).toMatch(/FLAG_DEBUGGABLE == 0/);
    expect(elseBranch![2]).toMatch(/addFlags\(WindowManager\.LayoutParams\.FLAG_SECURE\)/);
    expect(src.match(/FLAG_SECURE/g)).toHaveLength(1);
  });

  it('is linked on Android through a Package that returns the activity listener', () => {
    const file = path.join(KOTLIN, 'SnapshotGuardPackage.kt');
    // Autolinking finds a `*Package.kt` that imports expo's Package.
    expect(path.basename(file)).toMatch(/Package\.kt$/);
    const src = code(read(file));
    expect(src).toMatch(/import expo\.modules\.core\.interfaces\.Package\b/);
    expect(src).toMatch(/createReactActivityLifecycleListeners[\s\S]*listOf\(SnapshotGuardActivityListener\(\)\)/);
    expect(code(read(KOTLIN, 'SnapshotGuardActivityListener.kt'))).toMatch(/SnapshotGuard\.apply\(activity\)/);
  });

  it('covers on iOS from willResignActive to didBecomeActive, ends editing, and never authenticates', () => {
    const src = code(read(MODULE, 'ios', 'SnapshotGuardAppDelegateSubscriber.swift'));
    expect(src).toMatch(/#selector\(willResignActive\),\s*name: UIApplication\.willResignActiveNotification/);
    expect(src).toMatch(/#selector\(didEnterBackground\),\s*name: UIApplication\.didEnterBackgroundNotification/);
    expect(src).toMatch(/#selector\(didBecomeActive\),\s*name: UIApplication\.didBecomeActiveNotification/);
    expect(src).toMatch(/func willResignActive\(\) \{[\s\S]*endEditing\(true\)[\s\S]*show\(\)/);
    expect(src).not.toMatch(/becomeFirstResponder/);
    expect(src).not.toMatch(/LocalAuthentication|LAContext/);
    // No forced scene.
    expect(src).not.toMatch(/windowScene!|as! UIWindowScene/);
  });

  it('is not used by the app source (the JS App lock stays as it is)', () => {
    const sources = (dir: string): string[] =>
      fs.readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
        const p = path.join(dir, e.name);
        if (e.isDirectory()) {
          return e.name === '__tests__' ? [] : sources(p);
        }
        return /\.tsx?$/.test(e.name) ? [p] : [];
      });
    const files = sources(path.join(__dirname, '..'));
    expect(files.length).toBeGreaterThan(10);
    expect(files.filter((f) => /ottiri-snapshot-guard|SnapshotGuard/.test(fs.readFileSync(f, 'utf8')))).toEqual(
      [],
    );
  });
});

it('the cover is dark in every appearance, complete at once and without a file or an animation', () => {
  const src = code(read(MODULE, 'ios', 'SnapshotGuardAppDelegateSubscriber.swift'));
  expect(src).not.toMatch(/\.white\b|systemBackground/);
  expect(src).toMatch(/red: 0x10 \/ 255, green: 0x17 \/ 255, blue: 0x18 \/ 255, alpha: 1/);
  expect(src).not.toMatch(/UIImage|animate|DispatchQueue|asyncAfter/);
  const card = code(read(KOTLIN, 'SnapshotGuard.kt'));
  expect(card).toMatch(/setBackgroundColor\(GROUND\)/);
  expect(card).toMatch(/GROUND = 0xFF101718\.toInt\(\)/);
});
