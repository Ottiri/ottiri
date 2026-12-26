// Agent access for an agent Terminal: AccessScreen (src/screens).
import { useLocalSearchParams } from 'expo-router';
import { AccessScreen } from '../../../../screens/AccessScreen';

const one = (v: string | string[] | undefined): string => (Array.isArray(v) ? (v[0] ?? '') : (v ?? ''));

export default function AccessRoute() {
  const params = useLocalSearchParams<{ host: string; id: string }>();
  const hostKey = one(params.host);
  const id = one(params.id);
  return <AccessScreen key={`${hostKey}/${id}`} hostKey={hostKey} id={id} />;
}
