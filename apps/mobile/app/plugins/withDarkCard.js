// Config plugin: the app's empty card in the app switcher is dark, up to Android 12. Android takes
// the colour of its title from the first theme of the activity (the splash screen's) and the colour
// below it from the last (the app's own). Neither paints anything in the app. From Android 13 on,
// SnapshotGuard.kt sets the colours. In app.json this stands before expo-splash-screen, which
// writes the first theme: what stands first runs last.
const { AndroidConfig, withAndroidStyles } = require('expo/config-plugins');

const GROUND = '#101718';

const COLOURS = [
  [{ name: 'Theme.App.SplashScreen', parent: 'Theme.SplashScreen' }, 'android:colorPrimary'],
  [{ name: 'AppTheme', parent: 'Theme.AppCompat.DayNight.NoActionBar' }, 'android:colorBackground'],
];

function darkCard(styles) {
  return COLOURS.reduce(
    (all, [parent, name]) => AndroidConfig.Styles.assignStylesValue(all, { add: true, parent, name, value: GROUND }),
    styles,
  );
}

module.exports = (config) =>
  withAndroidStyles(config, (c) => {
    c.modResults = darkCard(c.modResults);
    return c;
  });
module.exports.darkCard = darkCard;
