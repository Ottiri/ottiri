const app = require('../../app.json').expo;
const { darkCard } = require('../withDarkCard');

const splash = { $: { name: 'Theme.App.SplashScreen', parent: 'Theme.SplashScreen' }, item: [{ $: { name: 'postSplashScreenTheme' }, _: '@style/AppTheme' }] };
const own = { $: { name: 'AppTheme', parent: 'Theme.AppCompat.DayNight.NoActionBar' }, item: [] };

it('colours the title in the first theme and the rest in the last, once', () => {
  const twice = darkCard(darkCard({ resources: { style: [own, splash] } }));
  const values = twice.resources.style.map((style) => style.item.map((i) => [i.$.name, i._]));
  expect(values).toEqual([
    [['android:colorBackground', '#101718']],
    [['postSplashScreenTheme', '@style/AppTheme'], ['android:colorPrimary', '#101718']],
  ]);
});

it('runs after the plugin that writes that theme', () => {
  const names = app.plugins.map((p) => (Array.isArray(p) ? p[0] : p));
  expect(names.indexOf('./plugins/withDarkCard')).toBeGreaterThanOrEqual(0);
  expect(names.indexOf('./plugins/withDarkCard')).toBeLessThan(names.indexOf('expo-splash-screen'));
});
