import { SymbolView, unstable_getMaterialSymbolSourceAsync, type AndroidSymbol, type SFSymbol } from 'expo-symbols';
import { useEffect, useState } from 'react';
import { Image, Platform, type ColorValue, type ImageSourcePropType } from 'react-native';

// The Android SymbolView renders scaled text in a fixed box. Rasterize the
// bundled glyph at the requested dp size instead. Only the labels should scale.
const images = new Map<string, Promise<ImageSourcePropType | null>>();
function materialIcon(name: AndroidSymbol, size: number) {
  const key = `${name}:${size}`;
  let image = images.get(key);
  if (!image) {
    image = unstable_getMaterialSymbolSourceAsync(name, size, '#000000').catch(() => {
      images.delete(key);
      return null;
    });
    images.set(key, image);
  }
  return image;
}

export function NavigationIcon({ name, size, tintColor }: {
  name: { ios: SFSymbol; android: AndroidSymbol }; size: number; tintColor: ColorValue;
}) {
  const [source, setSource] = useState<ImageSourcePropType | null>(null);
  useEffect(() => {
    if (Platform.OS !== 'android') return;
    let mounted = true;
    void materialIcon(name.android, size).then(image => { if (mounted) setSource(image); });
    return () => { mounted = false; };
  }, [name.android, size]);
  if (Platform.OS === 'android' && source) {
    return <Image accessible={false} source={source} style={{ width: size, height: size, tintColor }}
      onError={() => {
        // Android may evict Expo's raster. Fall back to the bundled font until remount.
        images.delete(`${name.android}:${size}`);
        setSource(null);
      }} />;
  }
  return <SymbolView name={name} size={size} tintColor={tintColor} />;
}
