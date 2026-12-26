import { useState } from 'react';
import { FlatList, Pressable, View } from 'react-native';
// Made by scripts/licences.mjs from what is built into the app.
import licences from '../licences.generated.json';
import { useAppearance } from '../theme/AppearanceProvider';
import { Icon } from '../ui/Icon';
import { minimumTarget, ThemedText as Text } from '../ui/ThemedControls';
import { useBottomInset } from '../ui/useBottomInset';

/** One entry per software and version; many share a text, so the texts are kept apart. */
export default function Licences() {
  const { palette } = useAppearance();
  const bottom = useBottomInset();
  const [open, setOpen] = useState<string | null>(null);
  return <FlatList
    testID="licences"
    style={{ backgroundColor: palette.bg }}
    contentContainerStyle={[{ paddingHorizontal: 16, paddingTop: 8 }, bottom]}
    data={licences.packages}
    extraData={open}
    keyExtractor={(p) => p.name}
    renderItem={({ item }) => {
      const isOpen = open === item.name;
      return <View style={{ borderBottomWidth: 1, borderBottomColor: palette.border }}>
        <Pressable accessibilityRole="button" accessibilityState={{ expanded: isOpen }} onPress={() => setOpen(isOpen ? null : item.name)}
          style={{ minHeight: minimumTarget(), flexDirection: 'row', alignItems: 'center', gap: 10, paddingVertical: 9 }}>
          <View style={{ flex: 1, gap: 2 }}>
            <Text style={{ fontSize: 14, fontWeight: '600' }}>{item.name}</Text>
            <Text style={{ fontSize: 12, color: palette.text2 }}>{item.licence}</Text>
          </View>
          <Icon name={isOpen ? 'chevron' : 'closed'} size={14} color={palette.text2} />
        </Pressable>
        {isOpen ? <Text selectable style={{ fontSize: 12, lineHeight: 17, color: palette.text2, paddingBottom: 12 }}>{licences.texts[item.text]}</Text> : null}
      </View>;
    }}
  />;
}
