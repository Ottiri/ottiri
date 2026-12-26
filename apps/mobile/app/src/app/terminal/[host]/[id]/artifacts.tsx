// The pages an agent made: ArtifactsScreen (src/screens).
import { useLocalSearchParams } from 'expo-router';
import { ArtifactsScreen } from '../../../../screens/ArtifactsScreen';

const one = (v: string | string[] | undefined): string => (Array.isArray(v) ? (v[0] ?? '') : (v ?? ''));

export default function ArtifactsRoute() {
  const params = useLocalSearchParams<{ host: string; id: string }>();
  return <ArtifactsScreen hostKey={one(params.host)} id={one(params.id)} />;
}
