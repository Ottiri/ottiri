import { fakeSummary } from '../ring/fake';
import type { DeviceStatus } from '../ring/types';
import { tapTarget } from '../push/taps';
import { host, snap } from '../../test/fixtures';

const paired: DeviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
const T = '0f8fad5b-d9cb-469f-a165-70867728950e';
const s = snap([host('h1', { kind: 'online' }, { kind: 'ready' }, [])]);

describe('tapTarget', () => {
  it('a daemon of the Ring and a Terminal id: its Chat View', () => {
    expect(tapTarget({ hostKey: 'key-h1', terminalId: T, status: 'needs-you' }, paired, s)).toEqual({ kind: 'chat', hostKey: 'key-h1', terminalId: T });
    // A tap record from before the status was kept: the Chat View.
    expect(tapTarget({ hostKey: 'key-h1', terminalId: T, status: '' }, paired, s)).toEqual({ kind: 'chat', hostKey: 'key-h1', terminalId: T });
  });

  it('an asks-access push: its Agent access', () => {
    expect(tapTarget({ hostKey: 'key-h1', terminalId: T, status: 'asks-access' }, paired, s)).toEqual({
      kind: 'access',
      hostKey: 'key-h1',
      terminalId: T,
    });
  });

  it('a Host this phone does not know: the Inbox', () => {
    expect(tapTarget({ hostKey: 'gone', terminalId: T, status: 'asks-access' }, paired, s)).toEqual({ kind: 'inbox' });
  });

  it('a malformed Terminal id, a forged handle (no tap) or no Ring: nothing', () => {
    expect(tapTarget({ hostKey: 'key-h1', terminalId: '../settings', status: '' }, paired, s)).toBeNull();
    expect(tapTarget(undefined, paired, s)).toBeNull();
    expect(tapTarget({ hostKey: 'key-h1', terminalId: T, status: '' }, { kind: 'unpaired' }, s)).toBeNull();
  });
});
