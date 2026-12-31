import { FakeRingClient, fakeSummary } from '../ring/fake';
import { RingError } from '../ring/types';
import { lockGuardedClient } from '../security/lockedClient';

describe('the lock-guarded RingClient', () => {
  it('sends nothing while locked, and passes everything through once unlocked', async () => {
    const fake = new FakeRingClient();
    fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
    let locked = true;
    const c = lockGuardedClient(fake, () => locked);
    const stale = expect.objectContaining({ failure: { kind: 'stale', reason: 'locked' } });
    await expect(c.relaunch('h', 't', true, 1)).rejects.toEqual(stale);
    await expect(c.closeTerminal('h', 't', 1)).rejects.toEqual(stale);
    await expect(c.persistTerminal('h', 't', true, 1)).rejects.toEqual(stale);
    await expect(c.moveTerminal('h', 't', 'one', 1)).rejects.toEqual(stale);
    await expect(c.createProject('One')).rejects.toEqual(stale);
    await expect(c.changeProject({ kind: 'delete', project: 'one' })).rejects.toEqual(stale);
    await expect(c.renameTerminal('h', 't', 'name', 1)).rejects.toEqual(stale);
    await expect(c.renameTerminal('h', 't', null, 1)).rejects.toEqual(stale);
    await expect(c.answerPrompt('h', 't', 7, 0, 1)).rejects.toEqual(stale);
    await expect(c.stopAgent('h', 't', 9, 1)).rejects.toEqual(stale);
    await expect(c.sendReply('h', 't', 'go on', 1, undefined, undefined, 'r1')).rejects.toEqual(stale);
    await expect(c.cancelReply('h', 't', 'r1')).rejects.toEqual(stale);
    await expect(c.acknowledgeInput('h', 't', 'observed-f', 1)).rejects.toEqual(stale);
    await expect(c.startChat({ hostKey: 'h', cwd: '/', agent: 'claude', message: 'hi', projectName: 'p' })).rejects.toBeInstanceOf(RingError);
    await expect(c.forget()).rejects.toEqual(stale);
    await expect(c.setAppLockAfterS(60)).rejects.toEqual(stale);
    await expect(
      c.resumeSession({ hostKey: 'h', cwd: '/p', agent: 'claude', sessionId: 's', title: 't', projectName: 'p' }),
    ).rejects.toEqual(stale);
    await expect(c.setFavourite({ hostKey: 'h', path: '/p', name: 'p' }, true)).rejects.toEqual(stale);
    // Reads pass: nothing is sent that a user would have sent.
    await expect(c.listPastSessions('h', '/p')).resolves.toEqual({ sessions: [], next: undefined });
    expect(c.favourites()).toEqual([]);
    c.markRead('h', 't', 1);
    const live = c.openLive('h', 't', () => {});
    expect(live.input('x')).toBe(false);
    expect(fake.calls.filter((x) => /^(move|createProject|deleteProject|rename|relaunch|close|startChat|forget|setAppLock|input|markRead|answerPrompt|stop|reply|reply-cancel|resumeSession|setFavourite|acknowledgeInput)/.test(x))).toEqual([]);
    // Locked in the middle of a handler: the check is at the call.
    locked = false;
    expect(live.input('y', 'observed-f', 7)).toBe(true);
    expect(fake.inputObservations).toEqual([{ completionId: 'observed-f', sessionEpoch: 7 }]);
    c.markRead('h', 't', 42, 'observed-f');
    expect(fake.calls).toContain('markRead:h:t:42:observed-f');
    await c.acknowledgeInput('h', 't', 'observed-f', 7);
    expect(fake.calls).toContain('acknowledgeInput:h:t:observed-f:7');
    await c.setAppLockAfterS(60);
    await expect(c.answerPrompt('h', 't', 7, 0, 1)).resolves.toBe('answered');
    await expect(c.stopAgent('h', 't', 9, 1)).resolves.toBe('asked');
    await expect(c.sendReply('h', 't', 'go on', 1, undefined, undefined, 'r2')).resolves.toBeUndefined();
    await expect(c.renameTerminal('h', 't', 'name', 1)).resolves.toBeUndefined();
    expect(fake.calls).toContain('rename:h:t:name');
    await expect(
      c.resumeSession({ hostKey: 'h', cwd: '/p', agent: 'claude', sessionId: 's', title: 't', projectName: 'p' }),
    ).resolves.toEqual({ terminal: 'resumed-1', existing: false });
    await expect(c.setFavourite({ hostKey: 'h', path: '/p', name: 'p' }, true)).resolves.toHaveLength(1);
    expect(fake.calls).toEqual(
      expect.arrayContaining(['input:y', 'setAppLockAfterS:60', 'answerPrompt:h:t:7:0:1', 'reply:h:t:go on:1']),
    );
    expect(c.appLockAfterS()).toBe(60);
  });

  it('puts an entitlement token while locked (it reaches no Host)', async () => {
    const fake = new FakeRingClient();
    const c = lockGuardedClient(fake, () => true);
    await expect(c.putEntitlement('oet1.t')).resolves.toEqual({ kind: 'stored' });
    c.setGatewayKeys(['k']);
    c.setHostedRelayUrl('wss://relay.example');
    expect(fake.calls).toEqual(['putEntitlement:oet1.t', 'setGatewayKeys:k', 'setHostedRelayUrl:wss://relay.example']);
  });

  it("the renewal of the Ring's access runs while locked: the one signed registration, this phone's entitlement, the Roster (ADR-0010)", async () => {
    const fake = new FakeRingClient();
    fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
    const c = lockGuardedClient(fake, () => true);
    const req = { ringId: fakeSummary.ringId, platform: 'ios' as const, atS: 1_800_000_000, proof: { type: 'grant' as const } };
    const signed = await c.gatewayRequest(req);
    expect(signed).toMatchObject({ ringId: fakeSummary.ringId, signKey: 'me-key' });
    expect(signed.rosters.length).toBeGreaterThan(0);
    // The lock does not widen it: still only for the Ring this phone is in.
    await expect(c.gatewayRequest({ ...req, ringId: 'an0therRingIdAbCdEfGhIjKlMnOpQrStUvWxYz01' })).rejects.toMatchObject({
      failure: { kind: 'stale', reason: 'ring-changed' },
    });
    await expect(
      c.noteOwnEntitlement(fakeSummary.ringId, 'me-key', { ref: 'grant:phone:me-key', tier: 'push', entitledUntil: 2_000_000_000 }),
    ).resolves.toBeUndefined();
    await expect(c.noteOwnEntitlement(fakeSummary.ringId, 'other-key', null)).rejects.toMatchObject({ failure: { kind: 'stale' } });
    await expect(c.refreshRoster()).resolves.toBeGreaterThan(0);
    expect(fake.ownNotes).toHaveLength(1);
    // Nothing a locked client can use to sign anything else.
    expect(Object.keys(c).filter((k) => /sign|claim/i.test(k))).toEqual([]);
    expect(c).not.toHaveProperty('grantClaim');
    expect(c).not.toHaveProperty('noteOwnPurchase');
  });

  it('refuses push settings while locked; a tap handle and the foreground pass', async () => {
    const fake = new FakeRingClient();
    fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
    let locked = true;
    const c = lockGuardedClient(fake, () => locked);
    const stale = expect.objectContaining({ failure: { kind: 'stale', reason: 'locked' } });
    await expect(c.setPushTriggers({ needsYou: false, finished: true })).rejects.toEqual(stale);
    const s = c.pushState();
    const commit = {
      ringId: s.ringId!,
      identity: s.identity!,
      revision: s.revision,
      blob: 'opb1.b',
      expiresAtS: 1,
      tokenDigest: 'd',
      texts: {} as never,
    };
    await expect(c.setPushEnrollment(commit)).rejects.toEqual(stale);
    await expect(c.clearPushEnrollment()).rejects.toEqual(stale);
    expect(fake.calls.filter((x) => /^(setPushTriggers|setPushEnrollment|clearPushEnrollment)/.test(x))).toEqual([]);
    fake.taps.set('h1', { hostKey: 'k', terminalId: 't', status: 'needs-you' });
    expect(c.takePushTap('h1')).toEqual({ hostKey: 'k', terminalId: 't', status: 'needs-you' });
    c.setForeground(false);
    expect(fake.foregroundCalls).toEqual([false]);
    locked = false;
    await c.setPushTriggers({ needsYou: false, finished: true });
    expect(fake.pushTriggers).toEqual({ needsYou: false, finished: true });
  });
});

describe('Ring changes under the lock', () => {
  it('refuses adding and removing a machine while locked; checks and dismissals pass', async () => {
    const fake = new FakeRingClient();
    fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
    let locked = true;
    const c = lockGuardedClient(fake, () => locked);
    const stale = expect.objectContaining({ failure: { kind: 'stale', reason: 'locked' } });
    await expect(c.approveDeviceCode('a b c d e f g h')).rejects.toEqual(stale);
    await expect(c.removeMachine('enr-1')).rejects.toEqual(stale);
    expect(fake.calls.filter((x) => /^(approveDeviceCode|removeMachine)/.test(x))).toEqual([]);
    // Nothing sent by these: a words check, a cancel, a check of a pending change, a dismissal.
    expect(c.checkDeviceCode('a b c d e f g h')).toEqual({ ok: true });
    c.cancelApproval();
    c.checkPending();
    c.dismissOutcome();
    expect(fake.calls).toEqual(['checkDeviceCode', 'cancelApproval', 'checkPending', 'dismissOutcome']);
    locked = false;
    await expect(c.approveDeviceCode('a b c d e f g h')).resolves.toEqual(expect.objectContaining({ names: ['new-machine'] }));
    await expect(c.removeMachine('enr-1')).resolves.toBeUndefined();
    expect(fake.calls).toEqual(expect.arrayContaining(['approveDeviceCode', 'removeMachine:enr-1']));
  });
});
