// Edge to edge: the last item of a scrolling screen must clear the gesture bar.
import { render } from '@testing-library/react-native';
import { Text } from 'react-native';
import { useBottomInset } from '../ui/useBottomInset';

jest.mock('react-native-safe-area-context', () => ({
  useSafeAreaInsets: () => ({ top: 0, left: 0, right: 0, bottom: 48 }),
}));

function Probe({ base }: { base?: number }) {
  return <Text testID="probe">{JSON.stringify(useBottomInset(base))}</Text>;
}

describe('useBottomInset', () => {
  it('adds the system bottom inset to the base padding', () => {
    const { getByTestId } = render(<Probe />);
    expect(JSON.parse(getByTestId('probe').props.children)).toEqual({ paddingBottom: 64 });
  });

  it('takes another base', () => {
    const { getByTestId } = render(<Probe base={0} />);
    expect(JSON.parse(getByTestId('probe').props.children)).toEqual({ paddingBottom: 48 });
  });
});
