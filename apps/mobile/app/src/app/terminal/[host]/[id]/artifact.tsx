// One page an agent made: ArtifactScreen (src/screens).
import { useLocalSearchParams } from 'expo-router';
import { ArtifactScreen } from '../../../../screens/ArtifactScreen';

const one = (v: string | string[] | undefined): string => (Array.isArray(v) ? (v[0] ?? '') : (v ?? ''));

export default function ArtifactRoute() {
  const params = useLocalSearchParams<{ host: string; id: string; artifact: string }>();
  return <ArtifactScreen hostKey={one(params.host)} artifact={one(params.artifact)} />;
}
