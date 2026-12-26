import { Redirect } from 'expo-router';
import { routeFor, useRing } from '../ring/context';

export default function Index() {
  const { status } = useRing();
  return <Redirect href={routeFor(status)} />;
}
