// A scriptable RingClient for tests and UI work (EXPO_PUBLIC_FAKE_RING=1).
import {
  type AgentCommand,
  RingError,
  emptySnapshot,
  type AnswerOutcome,
  type StopOutcome,
  type ApprovedMachine,
  type DeviceCodeCheck,
  type ChatEvent,
  type ChatSubscription,
  type DeviceStatus,
  type Favourite,
  type LiveEvent,
  type LiveTerminal,
  type NameCheck,
  type NamedProject,
  type ParamCheck,
  type GatewayRegistration,
  type GatewayRequestInput,
  type OfferPreview,
  type OwnEntitlement,
  type PastSession,
  type PastSessionsCursor,
  type PastSessionsPage,
  type ProjectChange,
  type ProjectChoice,
  type PushEnrollmentCommit,
  type PushSyncState,
  type PushTap,
  type PushTriggers,
  type PutOutcome,
  type RingClient,
  type RingFailure,
  type Rights,
  type RightsBasis,
  type RightsChange,
  type ReplyPhoto,
  type ReplyProgress,
  type ResumeResult,
  type ResumeSession,
  type RingSummary,
  type Snapshot,
  type StartChat,
  type UsageRead,
} from './types';

/** Past sessions per page, as the Rust core asks for them. */
export const FAKE_PAST_PAGE = 50;

export const fakeMe = {
  signKey: 'me-key',
  name: 'Pixel',
  role: 'mobile' as const,
  presence: { kind: 'online' as const },
  isMe: true,
};

export const fakeSummary: RingSummary = {
  ringId: 'r1ngIdAbCdEfGhIjKlMnOpQrStUvWxYz0123456789',
  relayUrl: 'wss://relay.example.com',
  rosterVersion: 3,
  me: fakeMe,
};

export const FAKE_OFFER = 'osp1.fake-offer';

export class FakeRingClient implements RingClient {
  private current: Snapshot = emptySnapshot;
  private subs = new Set<(s: Snapshot) => void>();
  private nextPairFailure: string | null = null;
  private pendingPair: { reject: (e: unknown) => void } | null = null;
  holdPair = false;
  deviceStatus: DeviceStatus = { kind: 'unpaired' };
  calls: string[] = [];
  pairedWith: { offer: string; name: string } | null = null;
  preview: OfferPreview = {
    ringId: fakeSummary.ringId,
    relayUrl: 'ws://127.0.0.1:47821',
    desktopSignKey: 'desk-key',
    expiresAt: Math.floor(Date.now() / 1000) + 600,
  };

  /** Pushes a snapshot to the app, as the Rust dispatcher does. */
  emit(s: Snapshot) {
    this.current = s;
    this.subs.forEach((cb) => cb(s));
  }

  failNextPair(code: string) {
    this.nextPairFailure = code;
  }

  status() {
    this.calls.push('status');
    return this.deviceStatus;
  }

  snapshot() {
    return this.current;
  }

  parseOffer(text: string): OfferPreview {
    if (!text.trim().startsWith('osp1.')) {
      throw new RingError({ kind: 'invalid-offer', message: 'not a pairing code' });
    }
    return this.preview;
  }

  pair(offer: string, name: string): Promise<RingSummary> {
    this.calls.push('pair');
    this.pairedWith = { offer, name };
    const code = this.nextPairFailure;
    this.nextPairFailure = null;
    if (code) {
      return Promise.reject(new RingError({ kind: 'pairing', code }));
    }
    if (this.holdPair) {
      return new Promise((_, reject) => {
        this.pendingPair = { reject };
      });
    }
    this.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
    return Promise.resolve(fakeSummary);
  }

  /** What a refresh waits for; at once when absent. */
  onRefresh: (() => Promise<void>) | null = null;

  async refresh() {
    this.calls.push('refresh');
    await this.onRefresh?.();
  }

  cancelPairing() {
    this.calls.push('cancelPairing');
    this.pendingPair?.reject(new RingError({ kind: 'pairing', code: 'cancelled' }));
    this.pendingPair = null;
  }

  /** The next connect fails like this; `keys-unavailable` also changes the status. */
  failConnect: RingFailure | null = null;

  /** Holds each connect until releaseConnect(), as a slow keystore or network does. */
  holdConnect = false;
  private pendingConnects: (() => void)[] = [];

  releaseConnect() {
    const p = this.pendingConnects;
    this.pendingConnects = [];
    p.forEach((resolve) => resolve());
  }

  async connect() {
    this.calls.push('connect');
    if (this.holdConnect) {
      await new Promise<void>((resolve) => this.pendingConnects.push(resolve));
    }
    const f = this.failConnect;
    if (f) {
      this.failConnect = null;
      if (f.kind === 'keys-unavailable') {
        this.deviceStatus = { kind: 'keys-unavailable', ring: fakeSummary };
      }
      throw new RingError(f);
    }
  }

  async disconnect() {
    this.calls.push('disconnect');
  }

  async forget() {
    this.calls.push('forget');
    this.leaveRing();
  }

  /** What Forget and this phone's own removal both do on the phone. */
  private leaveRing() {
    this.deviceStatus = { kind: 'unpaired' };
    this.lockAfterS = 300;
    this.favs = [];
    this.pushEnrollment = undefined;
    this.pushTriggers = { needsYou: true, finished: true, asksAccess: true };
    this.pushRevision += 1;
    this.taps.clear();
    this.emit(emptySnapshot);
  }

  noticeSeen(hostKey: string, terminalId: string, notice: string, done: boolean) {
    this.calls.push(`noticeSeen:${hostKey}:${terminalId}:${notice}${done ? ':done' : ''}`);
  }

  markRead(hostKey: string, terminalId: string, statusAtMs: number, completionId?: string) {
    this.calls.push(`markRead:${hostKey}:${terminalId}:${statusAtMs}${completionId ? `:${completionId}` : ''}`);
  }

  async acknowledgeInput(hostKey: string, terminalId: string, completionId: string, sessionEpoch: number) {
    this.calls.push(`acknowledgeInput:${hostKey}:${terminalId}:${completionId}:${sessionEpoch}`);
  }

  private chats = new Map<string, Set<(e: ChatEvent) => void>>();

  /** Open conversations of `hostKey`/`terminalId` (not closed). */
  openChats(hostKey: string, terminalId: string): number {
    return this.chats.get(`${hostKey}:${terminalId}`)?.size ?? 0;
  }

  /** Delivers `e` to every open conversation of the Terminal, as the Rust dispatcher does. */
  emitChat(hostKey: string, terminalId: string, e: ChatEvent) {
    this.chats.get(`${hostKey}:${terminalId}`)?.forEach((cb) => cb(e));
  }

  openChat(hostKey: string, terminalId: string, cb: (e: ChatEvent) => void): ChatSubscription {
    const key = `${hostKey}:${terminalId}`;
    this.calls.push(`openChat:${key}`);
    const set = this.chats.get(key) ?? new Set();
    this.chats.set(key, set);
    // Each subscription is its own listener, even for the same callback.
    const listener = (e: ChatEvent) => cb(e);
    set.add(listener);
    let open = true;
    return {
      loadOlder: () => {
        if (open) {
          this.calls.push(`loadOlder:${key}`);
        }
      },
      dismissLeftInInput: () => {
        if (open) {
          this.calls.push(`dismissLeftInInput:${key}`);
        }
      },
      close: () => {
        if (open) {
          open = false;
          set.delete(listener);
          this.calls.push(`closeChat:${key}`);
        }
      },
    };
  }

  // ---- New chat -------------------------------------------------------------------------

  /** Each Host's Projects; a Host without an entry has none. */
  projects = new Map<string, ProjectChoice[]>();
  /** The next listProjects of a Host fails like this. */
  failProjects = new Map<string, RingFailure>();
  /** Holds every listProjects until releaseProjects(hostKey) (in any order). */
  holdProjects = false;
  private heldProjects: { hostKey: string; release: () => void }[] = [];
  /** What the next startChat does: a Terminal id, a failure, or `hold` (until releaseStart). */
  startChatResult: { id: string } | { failure: RingFailure } | 'hold' = { id: 'new-1' };
  private heldStart: { resolve: (id: string) => void; reject: (e: unknown) => void } | null = null;
  lastHost: string | undefined;
  /** What every startChat asked for. */
  started: StartChat[] = [];

  releaseProjects(hostKey: string) {
    const [now, later] = [
      this.heldProjects.filter((p) => p.hostKey === hostKey),
      this.heldProjects.filter((p) => p.hostKey !== hostKey),
    ];
    this.heldProjects = later;
    now.forEach((p) => p.release());
  }

  /** Settles a held startChat: with an id, or failing like `failure`. */
  releaseStart(r: { id: string } | { failure: RingFailure }) {
    const h = this.heldStart;
    this.heldStart = null;
    if (!h) {
      return;
    }
    if ('id' in r) {
      h.resolve(r.id);
    } else {
      h.reject(new RingError(r.failure));
    }
  }

  async listProjects(hostKey: string): Promise<ProjectChoice[]> {
    this.calls.push(`listProjects:${hostKey}`);
    if (this.holdProjects) {
      await new Promise<void>((release) => this.heldProjects.push({ hostKey, release }));
    }
    const f = this.failProjects.get(hostKey);
    if (f) {
      this.failProjects.delete(hostKey);
      throw new RingError(f);
    }
    return this.projects.get(hostKey) ?? [];
  }

  startChat(req: StartChat): Promise<string> {
    this.started.push(req);
    this.calls.push(`startChat:${req.hostKey}:${req.agent}:${req.cwd}:${req.message}`);
    const r = this.startChatResult;
    if (r === 'hold') {
      return new Promise((resolve, reject) => {
        this.heldStart = { resolve, reject };
      });
    }
    if ('failure' in r) {
      return Promise.reject(new RingError(r.failure));
    }
    this.lastHost = req.hostKey;
    return Promise.resolve(r.id);
  }

  lastChatHost() {
    return this.lastHost;
  }

  // ---- Agent-subscription usage ---------------------------------------------------------

  /** Each Host's usage answers (JSON text) by `${hostKey}:${read}`; absent: `{}`. */
  usage = new Map<string, string>();
  /** Every readUsage of `${hostKey}:${read}` fails like this, until removed. */
  failUsage = new Map<string, RingFailure>();
  /** Holds every readUsage until releaseUsage() (in order). */
  holdUsage = false;
  private heldUsage: (() => void)[] = [];

  /** What opening or deleting an Artifact fails with, by its id. */
  failArtifact = new Map<string, RingFailure>();

  /** While it is set, an Artifact is on its way and this far. */
  artifactOnItsWay: { words: string; part: number | null } | null = null;
  private heldArtifact: (() => void) | null = null;

  artifactProgress(): { words: string; part: number | null } | null {
    return this.artifactOnItsWay;
  }

  stopArtifact(hostKey: string, artifact: string): void {
    this.calls.push(`stopArtifact:${hostKey}:${artifact}`);
    this.artifactArrives();
  }

  artifactArrives(): void {
    this.artifactOnItsWay = null;
    this.heldArtifact?.();
  }

  async openArtifact(hostKey: string, artifact: string): Promise<string> {
    this.calls.push(`openArtifact:${hostKey}:${artifact}`);
    if (this.artifactOnItsWay) await new Promise<void>((done) => { this.heldArtifact = done; });
    const f = this.failArtifact.get(artifact);
    if (f) throw new RingError(f);
    return `http://127.0.0.1:4000/open/${this.calls.length}`;
  }

  async dismissArtifact(hostKey: string, artifact: string, version: number): Promise<void> {
    this.calls.push(`dismissArtifact:${hostKey}:${artifact}:${version}`);
    const f = this.failArtifact.get(artifact);
    if (f) throw new RingError(f);
  }

  async deleteArtifact(hostKey: string, artifact: string): Promise<void> {
    this.calls.push(`deleteArtifact:${hostKey}:${artifact}`);
    const f = this.failArtifact.get(artifact);
    if (f) throw new RingError(f);
  }

  /** Settles every held readUsage. */
  releaseUsage() {
    const held = this.heldUsage;
    this.heldUsage = [];
    held.forEach((r) => r());
  }

  async readUsage(hostKey: string, read: UsageRead, signal?: AbortSignal): Promise<string> {
    this.calls.push(`readUsage:${hostKey}:${read}`);
    if (this.holdUsage) {
      await new Promise<void>((release) => this.heldUsage.push(release));
    }
    if (signal?.aborted) {
      throw new RingError({ kind: 'internal', message: 'aborted' });
    }
    const f = this.failUsage.get(`${hostKey}:${read}`);
    if (f) {
      throw new RingError(f);
    }
    return this.usage.get(`${hostKey}:${read}`) ?? '{}';
  }

  // ---- Past sessions and favourites ---------------------------------------------------

  /** Each Project's past sessions, newest first, by `${hostKey}:${cwd}`. */
  pastSessions = new Map<string, PastSession[]>();
  /** The next listPastSessions of a Project (`${hostKey}:${cwd}`) fails like this. */
  failPast = new Map<string, RingFailure>();
  /** Holds every listPastSessions until releasePast() (in order). */
  holdPast = false;
  private heldPast: (() => void)[] = [];
  /** What the next resumeSession does: its result, a failure, or `hold` (until releaseResume). */
  resumeResult: ResumeResult | { failure: RingFailure } | 'hold' = { terminal: 'resumed-1', existing: false };
  private heldResume: { resolve: (r: ResumeResult) => void; reject: (e: unknown) => void } | null = null;
  /** The starred Projects (prefs.json; forget clears them). */
  favs: Favourite[] = [];
  /** The next setFavourite fails like this. */
  failFavourite: RingFailure | null = null;
  /** Holds each setFavourite (stored and answered only at releaseFavourite). */
  holdFavourite = false;
  private heldFavourites: (() => void)[] = [];

  /** Stores and answers the oldest held setFavourite. */
  releaseFavourite() {
    this.heldFavourites.shift()?.();
  }

  /** Settles the oldest held listPastSessions. */
  releasePast() {
    this.heldPast.shift()?.();
  }

  async listPastSessions(
    hostKey: string,
    cwd: string,
    before?: PastSessionsCursor,
    signal?: AbortSignal,
  ): Promise<PastSessionsPage> {
    this.calls.push(`listPastSessions:${hostKey}:${cwd}:${before ? `${before.agent}/${before.id}` : '-'}`);
    if (this.holdPast) {
      await new Promise<void>((release) => this.heldPast.push(release));
    }
    if (signal?.aborted) {
      throw new RingError({ kind: 'internal', message: 'aborted' });
    }
    const key = `${hostKey}:${cwd}`;
    const f = this.failPast.get(key);
    if (f) {
      this.failPast.delete(key);
      throw new RingError(f);
    }
    const all = this.pastSessions.get(key) ?? [];
    const from = before ? all.findIndex((s) => s.agent === before.agent && s.id === before.id) + 1 : 0;
    const sessions = all.slice(from, from + FAKE_PAST_PAGE);
    const last = sessions[sessions.length - 1];
    const more = from + FAKE_PAST_PAGE < all.length;
    return {
      sessions,
      next: more && last ? { modifiedMs: last.modifiedMs, agent: last.agent, id: last.id } : undefined,
    };
  }

  resumeSession(req: ResumeSession): Promise<ResumeResult> {
    this.calls.push(`resumeSession:${req.hostKey}:${req.cwd}:${req.agent}:${req.sessionId}:${req.title}`);
    const r = this.resumeResult;
    if (r === 'hold') {
      return new Promise((resolve, reject) => {
        this.heldResume = { resolve, reject };
      });
    }
    return 'failure' in r ? Promise.reject(new RingError(r.failure)) : Promise.resolve(r);
  }

  /** Settles a held resumeSession. */
  releaseResume(r: ResumeResult | { failure: RingFailure }) {
    const h = this.heldResume;
    this.heldResume = null;
    if (h) {
      if ('failure' in r) {
        h.reject(new RingError(r.failure));
      } else {
        h.resolve(r);
      }
    }
  }

  favourites(): Favourite[] {
    return this.favs.map((f) => ({ ...f }));
  }

  async setFavourite(fav: { hostKey: string; path: string; name: string }, on: boolean): Promise<Favourite[]> {
    this.calls.push(`setFavourite:${fav.hostKey}:${fav.path}:${on}`);
    if (this.holdFavourite) {
      await new Promise<void>((release) => this.heldFavourites.push(release));
    }
    const f = this.failFavourite;
    if (f) {
      this.failFavourite = null;
      throw new RingError(f);
    }
    if (this.deviceStatus.kind !== 'paired') {
      throw new RingError({ kind: 'not-paired' });
    }
    const at = this.favs.findIndex((x) => x.hostKey === fav.hostKey && x.path === fav.path);
    if (on && at < 0) {
      this.favs = [...this.favs, { ...fav, addedAtMs: Date.now() }];
    } else if (!on && at >= 0) {
      this.favs = this.favs.filter((_, i) => i !== at);
    }
    return this.favourites();
  }

  /** The App lock's timeout, as prefs.json keeps it (forget brings back the default). */
  lockAfterS = 300;
  /** The next setAppLockAfterS fails like this. */
  failLockSave: RingFailure | null = null;

  appLockAfterS() {
    return this.lockAfterS;
  }

  async setAppLockAfterS(s: number) {
    this.calls.push(`setAppLockAfterS:${s}`);
    const f = this.failLockSave;
    if (f) {
      this.failLockSave = null;
      throw new RingError(f);
    }
    if (![0, 60, 300, 900, 3600].includes(s)) {
      throw new RingError({ kind: 'internal', message: 'not an App lock timeout' });
    }
    if (this.deviceStatus.kind !== 'paired') {
      throw new RingError({ kind: 'not-paired' });
    }
    this.lockAfterS = s;
  }

  /** The open Terminal View's callback (one at a time, like the Rust core). */
  private live: { cb: (e: LiveEvent) => void; open: boolean } | null = null;
  /** What input() returns. */
  liveAttached = true;
  inputObservations: { completionId?: string; sessionEpoch?: number }[] = [];

  /** Whether a Terminal View is open (not closed). */
  liveOpen(): boolean {
    return !!this.live?.open;
  }

  /** Delivers `e` to the open Terminal View, as the Rust dispatcher does. */
  emitLive(e: LiveEvent) {
    if (this.live?.open) {
      this.live.cb(e);
    }
  }

  openLive(hostKey: string, terminalId: string, cb: (e: LiveEvent) => void): LiveTerminal {
    this.calls.push(`openLive:${hostKey}:${terminalId}`);
    if (this.live?.open) {
      this.live.open = false;
      this.calls.push('closeLive');
    }
    const live = { cb, open: true };
    this.live = live;
    return {
      input: (s, completionId, sessionEpoch) => {
        if (!live.open) {
          return false;
        }
        this.inputObservations.push({ completionId, sessionEpoch });
        this.calls.push(`input:${s}`);
        return this.liveAttached;
      },
      resize: (c, r) => {
        if (live.open) {
          this.calls.push(`resize:${c}x${r}`);
        }
      },
      close: () => {
        if (live.open) {
          live.open = false;
          this.calls.push('closeLive');
        }
      },
    };
  }

  // ---- Close and Relaunch ---------------------------------------------------------------

  /** What the next closeTerminal does: succeed, fail like this, or `hold` (until releaseClose). */
  closeResult: 'ok' | { failure: RingFailure } | 'hold' = 'ok';
  /** What the next relaunch does: its answer, a failure, or `hold` (until releaseRelaunch). */
  relaunchResult: boolean | { failure: RingFailure } | 'hold' = true;
  private heldClose: { resolve: () => void; reject: (e: unknown) => void } | null = null;
  private heldRelaunch: { resolve: (r: boolean) => void; reject: (e: unknown) => void } | null = null;

  /**
   * The Host session the core has now, per Host (as the native core checks it); a request
   * for another one is `stale` and is not sent. Unset: any.
   */
  sessionEpochs = new Map<string, number>();

  private staleSession(hostKey: string, epoch: number): boolean {
    const now = this.sessionEpochs.get(hostKey);
    return now !== undefined && now !== epoch;
  }

  persistTerminal(hostKey: string, terminalId: string, on: boolean, sessionEpoch: number): Promise<void> {
    if (this.staleSession(hostKey, sessionEpoch)) {
      return Promise.reject(new RingError({ kind: 'stale', reason: 'session' }));
    }
    this.calls.push(`persist:${hostKey}:${terminalId}:${on}`);
    return Promise.resolve();
  }

  // ---- Projects ---------------------------------------------------------------------------

  /** What the folders of every Host suggest. */
  suggestions = new Map<string, NamedProject>();
  /** The next change of a Project or role, or move into one, fails like this. */
  failProject: RingFailure | null = null;

  private projectCall(call: string): Promise<void> {
    this.calls.push(call);
    const f = this.failProject;
    this.failProject = null;
    return f ? Promise.reject(new RingError(f)) : Promise.resolve();
  }

  moveTerminal(hostKey: string, terminalId: string, project: string, sessionEpoch: number): Promise<void> {
    if (this.staleSession(hostKey, sessionEpoch)) {
      return Promise.reject(new RingError({ kind: 'stale', reason: 'session' }));
    }
    return this.projectCall(`move:${hostKey}:${terminalId}:${project}`);
  }

  setRole(hostKey: string, terminalId: string, role: string, sessionEpoch: number): Promise<void> {
    if (this.staleSession(hostKey, sessionEpoch)) {
      return Promise.reject(new RingError({ kind: 'stale', reason: 'session' }));
    }
    return this.projectCall(`role:${hostKey}:${terminalId}:${role}`);
  }

  projectsAt(hostKey: string, folders: string[]): Promise<(NamedProject | undefined)[]> {
    this.calls.push(`projectsAt:${hostKey}:${folders.join(',')}`);
    return Promise.resolve(folders.map((f) => this.suggestions.get(f)));
  }

  checkProjectName(text: string): NameCheck {
    return this.nameCheck(text);
  }

  async createProject(name: string): Promise<string> {
    await this.projectCall(`createProject:${name}`);
    return `new-${name}`;
  }

  changeProject(c: ProjectChange): Promise<void> {
    return this.projectCall([`${c.kind}Project`, ...Object.values(c).slice(1)].join(':'));
  }

  closeTerminal(hostKey: string, terminalId: string, sessionEpoch: number, persistent = false): Promise<void> {
    if (this.staleSession(hostKey, sessionEpoch)) {
      this.calls.push(`close-stale:${hostKey}:${terminalId}`);
      return Promise.reject(new RingError({ kind: 'stale', reason: 'session' }));
    }
    this.calls.push(`${persistent ? 'close-persistent' : 'close'}:${hostKey}:${terminalId}`);
    const r = this.closeResult;
    if (r === 'hold') {
      return new Promise((resolve, reject) => {
        this.heldClose = { resolve, reject };
      });
    }
    return r === 'ok' ? Promise.resolve() : Promise.reject(new RingError(r.failure));
  }

  relaunch(hostKey: string, terminalId: string, skip: boolean, sessionEpoch: number): Promise<boolean> {
    if (this.staleSession(hostKey, sessionEpoch)) {
      this.calls.push(`relaunch-stale:${hostKey}:${terminalId}:${skip}`);
      return Promise.reject(new RingError({ kind: 'stale', reason: 'session' }));
    }
    this.calls.push(`relaunch:${hostKey}:${terminalId}:${skip}`);
    const r = this.relaunchResult;
    if (r === 'hold') {
      return new Promise((resolve, reject) => {
        this.heldRelaunch = { resolve, reject };
      });
    }
    return typeof r === 'boolean' ? Promise.resolve(r) : Promise.reject(new RingError(r.failure));
  }

  // ---- Startup Parameters -------------------------------------------

  /** What the next applyStartupParameters does: its answer, a failure, or `hold` (until releaseParams). */
  paramsResult: boolean | { failure: RingFailure } | 'hold' = true;
  private heldParams: { resolve: (r: boolean) => void; reject: (e: unknown) => void; op: number } | null = null;
  /** Operations withdrawn by cancelStartupParameters. */
  cancelledParams: number[] = [];
  /** Entries held by a Terminal now: removeOfferedParameter refuses them. */
  heldOffered = new Set<string>();

  applyStartupParameters(
    hostKey: string,
    terminalId: string,
    parameters: string[],
    agentSession: string,
    sessionEpoch: number,
    op: number,
  ): Promise<boolean> {
    if (this.staleSession(hostKey, sessionEpoch)) {
      this.calls.push(`params-stale:${hostKey}:${terminalId}:${JSON.stringify(parameters)}`);
      return Promise.reject(new RingError({ kind: 'stale', reason: 'session' }));
    }
    this.calls.push(`params:${hostKey}:${terminalId}:${JSON.stringify(parameters)}`);
    this.paramsSessions.push(agentSession);
    const r = this.paramsResult;
    if (r === 'hold') {
      return new Promise((resolve, reject) => {
        this.heldParams = { resolve, reject, op };
      });
    }
    return typeof r === 'boolean' ? Promise.resolve(r) : Promise.reject(new RingError(r.failure));
  }

  /** The agent session of each applyStartupParameters, in order. */
  paramsSessions: string[] = [];

  private paramsOps = 0;
  beginStartupParameters(): number {
    return ++this.paramsOps;
  }

  /** Withdraws a held call as the core does before its frame is written. */
  cancelStartupParameters(op: number): boolean {
    this.calls.push(`params-cancel:${op}`);
    this.cancelledParams.push(op);
    const h = this.heldParams;
    if (h && h.op === op && this.paramsQueued) {
      this.heldParams = null;
      h.reject(new RingError({ kind: 'stale', reason: 'cancelled' }));
      return true;
    }
    return false;
  }

  /** A held call counts as not yet written (cancelStartupParameters withdraws it). */
  paramsQueued = true;

  /** Settles a held applyStartupParameters. */
  releaseParams(r: boolean | { failure: RingFailure } = true) {
    const h = this.heldParams;
    this.heldParams = null;
    if (h) {
      if (typeof r === 'boolean') {
        h.resolve(r);
      } else {
        h.reject(new RingError(r.failure));
      }
    }
  }

  /** The test double of the shared entry check (the real one is the Rust core's). */
  checkStartupParameter(text: string): ParamCheck {
    const entry = text.trim();
    if (!entry) {
      return { ok: false, reason: 'empty' };
    }
    if (new TextEncoder().encode(entry).length > 200) {
      return { ok: false, reason: 'too-long' };
    }
    if (/\p{Cc}/u.test(entry)) {
      return { ok: false, reason: 'control' };
    }
    return { ok: true, entry };
  }

  private setOffered(agent: string, entries: string[]) {
    const o = { ...(this.current.offeredParameters ?? {}) };
    if (entries.length > 0) {
      o[agent] = entries;
    } else {
      delete o[agent];
    }
    this.emit({ ...this.current, offeredParameters: o });
  }

  async addOfferedParameters(agent: string, entries: string[]): Promise<void> {
    this.calls.push(`addOffered:${agent}:${JSON.stringify(entries)}`);
    const have = this.current.offeredParameters?.[agent] ?? [];
    const add = entries.filter((e, i) => !have.includes(e) && entries.indexOf(e) === i);
    if (add.length > 0) {
      this.setOffered(agent, [...have, ...add]);
    }
  }

  async removeOfferedParameter(agent: string, entry: string): Promise<boolean> {
    this.calls.push(`removeOffered:${agent}:${entry}`);
    if (this.heldOffered.has(entry)) {
      return false;
    }
    const have = this.current.offeredParameters?.[agent] ?? [];
    this.setOffered(agent, have.filter((e) => e !== entry));
    return true;
  }

  // ---- Agent access -----------------------------------------------------

  /** What the next changeRights does: its answer, a failure, or `hold` (until releaseRights). */
  rightsResult: Rights | { failure: RingFailure } | 'hold' = {
    links: [],
    inbound: [],
    control: false,
    requests: [],
    answered: [],
  };
  /** Every changeRights that would reach the computer, in order. */
  rightsChanges: { hostKey: string; holderId: string; change: RightsChange; basis: RightsBasis; op: number }[] = [];
  /**
   * The rights revision the core has now, per Host (as the native core checks it); a change
   * confirmed against another one is `stale` `rights`. Unset: any.
   */
  rightsRevisions = new Map<string, number>();
  private heldRights: { resolve: (r: Rights) => void; reject: (e: unknown) => void; op: number } | null = null;
  private rightsOps = 0;
  private usedRightsOps = new Set<number>();
  private cancelledRightsOps = new Set<number>();
  /** What each token was minted for (as the core binds it to the change). */
  private rightsOpFor = new Map<number, string>();
  /** A held change counts as not yet written (cancelRightsChange withdraws it). */
  rightsQueued = true;

  changeRights(hostKey: string, holderId: string, change: RightsChange, basis: RightsBasis, op: number): Promise<Rights> {
    const tag = `${hostKey}:${holderId}:${JSON.stringify(change)}`;
    if (this.cancelledRightsOps.has(op)) {
      this.calls.push(`rights-cancelled:${tag}`);
      return Promise.reject(new RingError({ kind: 'stale', reason: 'cancelled' }));
    }
    if (op <= 0 || op > this.rightsOps || this.usedRightsOps.has(op)) {
      this.calls.push(`rights-used:${tag}`);
      return Promise.reject(new RingError({ kind: 'stale', reason: 'used' }));
    }
    this.usedRightsOps.add(op);
    if (this.rightsOpFor.get(op) !== tag) {
      this.calls.push(`rights-mismatch:${tag}`);
      return Promise.reject(new RingError({ kind: 'stale', reason: 'mismatch' }));
    }
    if (this.staleSession(hostKey, basis.sessionEpoch)) {
      this.calls.push(`rights-stale:${tag}`);
      return Promise.reject(new RingError({ kind: 'stale', reason: 'session' }));
    }
    const rev = this.rightsRevisions.get(hostKey);
    if (rev !== undefined && rev !== basis.rightsRevision) {
      this.calls.push(`rights-stale:${tag}`);
      return Promise.reject(new RingError({ kind: 'stale', reason: 'rights' }));
    }
    this.calls.push(`rights:${tag}`);
    this.rightsChanges.push({ hostKey, holderId, change, basis, op });
    const r = this.rightsResult;
    if (r === 'hold') {
      return new Promise((resolve, reject) => {
        this.heldRights = { resolve, reject, op };
      });
    }
    return 'failure' in r ? Promise.reject(new RingError(r.failure)) : Promise.resolve(r);
  }

  beginRightsChange(hostKey: string, holderId: string, change: RightsChange): number {
    this.rightsOps += 1;
    this.rightsOpFor.set(this.rightsOps, `${hostKey}:${holderId}:${JSON.stringify(change)}`);
    this.calls.push(`rights-begin:${this.rightsOps}`);
    return this.rightsOps;
  }

  /** Withdraws an operation as the core does: before its call, or while its frame is queued. */
  cancelRightsChange(op: number): boolean {
    this.calls.push(`rights-cancel:${op}`);
    const h = this.heldRights;
    if (h && h.op === op && this.rightsQueued) {
      this.heldRights = null;
      h.reject(new RingError({ kind: 'stale', reason: 'cancelled' }));
      return true;
    }
    if (op > 0 && op <= this.rightsOps && !this.usedRightsOps.has(op)) {
      this.cancelledRightsOps.add(op);
      return true;
    }
    return false;
  }

  /** Settles a held changeRights. */
  releaseRights(r: Rights | { failure: RingFailure }) {
    const h = this.heldRights;
    this.heldRights = null;
    if (h) {
      if ('failure' in r) {
        h.reject(new RingError(r.failure));
      } else {
        h.resolve(r);
      }
    }
  }

  // ---- Rename -------------------------------------------------------------------

  /**
   * The name check: the real rules live in the Rust core (ottiri-protocol), so a test says
   * what it answers. Default: any text, trimmed by the test's own choice (unchanged here).
   */
  nameCheck: (text: string) => NameCheck = (text) => ({ ok: true, name: text });
  /** What the next renameTerminal does: succeed, fail like this, or `hold` (until releaseRename). */
  renameResult: 'ok' | { failure: RingFailure } | 'hold' = 'ok';
  private heldRename: { resolve: () => void; reject: (e: unknown) => void } | null = null;

  checkTerminalName(text: string): NameCheck {
    return this.nameCheck(text);
  }

  renameTerminal(hostKey: string, terminalId: string, name: string | null, sessionEpoch: number): Promise<void> {
    if (this.staleSession(hostKey, sessionEpoch)) {
      this.calls.push(`rename-stale:${hostKey}:${terminalId}`);
      return Promise.reject(new RingError({ kind: 'stale', reason: 'session' }));
    }
    this.calls.push(`rename:${hostKey}:${terminalId}:${name === null ? '<auto>' : name}`);
    const r = this.renameResult;
    if (r === 'hold') {
      return new Promise((resolve, reject) => {
        this.heldRename = { resolve, reject };
      });
    }
    return r === 'ok' ? Promise.resolve() : Promise.reject(new RingError(r.failure));
  }

  /** Settles a held renameTerminal. */
  releaseRename(r: 'ok' | { failure: RingFailure } = 'ok') {
    const h = this.heldRename;
    this.heldRename = null;
    if (h) {
      if (r === 'ok') {
        h.resolve();
      } else {
        h.reject(new RingError(r.failure));
      }
    }
  }

  // ---- Permission Prompts ---------------------------------------------------------------

  /**
   * What the next answerPrompt does: its outcome, a failure (`indeterminate`, `host-offline`,
   * `stale`, …), or `hold` (until releaseAnswer).
   */
  answerResult: AnswerOutcome | { failure: RingFailure } | 'hold' = 'answered';
  private heldAnswer: { resolve: (r: AnswerOutcome) => void; reject: (e: unknown) => void } | null = null;

  answerPrompt(
    hostKey: string,
    terminalId: string,
    promptId: number,
    option: number,
    sessionEpoch: number,
  ): Promise<AnswerOutcome> {
    if (this.staleSession(hostKey, sessionEpoch)) {
      this.calls.push(`answerPrompt-stale:${hostKey}:${terminalId}:${promptId}:${option}`);
      return Promise.reject(new RingError({ kind: 'stale', reason: 'session' }));
    }
    this.calls.push(`answerPrompt:${hostKey}:${terminalId}:${promptId}:${option}:${sessionEpoch}`);
    const r = this.answerResult;
    if (r === 'hold') {
      return new Promise((resolve, reject) => {
        this.heldAnswer = { resolve, reject };
      });
    }
    return typeof r === 'string' ? Promise.resolve(r) : Promise.reject(new RingError(r.failure));
  }

  /** Settles a held answerPrompt. */
  releaseAnswer(r: AnswerOutcome | { failure: RingFailure } = 'answered') {
    const h = this.heldAnswer;
    this.heldAnswer = null;
    if (h) {
      if (typeof r === 'string') {
        h.resolve(r);
      } else {
        h.reject(new RingError(r.failure));
      }
    }
  }

  /** What the next stopAgent does. */
  stopResult: StopOutcome | { failure: RingFailure } = 'asked';

  stopAgent(hostKey: string, terminalId: string, statusAtMs: number, sessionEpoch: number): Promise<StopOutcome> {
    if (this.staleSession(hostKey, sessionEpoch)) {
      return Promise.reject(new RingError({ kind: 'stale', reason: 'session' }));
    }
    this.calls.push(`stop:${hostKey}:${terminalId}:${statusAtMs}:${sessionEpoch}`);
    const r = this.stopResult;
    return typeof r === 'string' ? Promise.resolve(r) : Promise.reject(new RingError(r.failure));
  }

  /** What every agent offers. */
  commands: AgentCommand[] = [];

  agentCommands(hostKey: string, terminalId: string): Promise<AgentCommand[]> {
    this.calls.push(`commands:${hostKey}:${terminalId}`);
    return Promise.resolve(this.commands);
  }

  // ---- Chat View replies -----------------------------------------------------------------

  /**
   * What the next sendReply does: succeed, fail like this (`indeterminate`, `host-offline`,
   * `reply-refused`, …), `hold` (until releaseReply), or `queue` (held like `hold`, and the
   * computer holds it: its progress says `queued`). Held replies settle in order.
   */
  sendReplyResult: 'ok' | { failure: RingFailure } | 'hold' | 'queue' = 'ok';
  private heldReplies: {
    replyId: string;
    resolve: () => void;
    reject: (e: unknown) => void;
    onProgress?: (p: ReplyProgress) => void;
  }[] = [];

  /** The photos sent with replies, in order (`reply:…:photo` in `calls`). */
  replyPhotos: ReplyPhoto[] = [];
  replyObservations: (string | undefined)[] = [];
  /** The id of each reply sent, in order. */
  replyIds: string[] = [];
  /** Each reply's progress listener, also after its outcome (a late report). */
  private replyListeners = new Map<string, (p: ReplyProgress) => void>();
  private nextReplyId = 0;
  /** What the next cancelReply answers when the reply is held (true: it is taken back). */
  cancelReplyResult: boolean | { failure: RingFailure } = true;

  sendReply(
    hostKey: string,
    terminalId: string,
    text: string,
    sessionEpoch: number,
    photo: ReplyPhoto | undefined,
    handledCompletionId: string | undefined,
    replyId: string,
    onProgress?: (p: ReplyProgress) => void,
  ): Promise<void> {
    if (this.staleSession(hostKey, sessionEpoch)) {
      this.calls.push(`reply-stale:${hostKey}:${terminalId}:${text}`);
      return Promise.reject(new RingError({ kind: 'stale', reason: 'session' }));
    }
    this.calls.push(`reply:${hostKey}:${terminalId}:${text}:${sessionEpoch}${photo ? ':photo' : ''}`);
    if (photo) {
      this.replyPhotos.push(photo);
    }
    this.replyObservations.push(handledCompletionId);
    this.replyIds.push(replyId);
    if (onProgress) {
      this.replyListeners.set(replyId, onProgress);
    }
    const r = this.sendReplyResult;
    if (r === 'hold' || r === 'queue') {
      return new Promise((resolve, reject) => {
        this.heldReplies.push({ replyId, resolve, reject, onProgress });
        if (r === 'queue') {
          onProgress?.('queued');
        }
      });
    }
    return r === 'ok' ? Promise.resolve() : Promise.reject(new RingError(r.failure));
  }

  newReplyId(): string {
    this.nextReplyId += 1;
    return `reply-${this.nextReplyId}`;
  }

  cancelReply(hostKey: string, terminalId: string, replyId: string): Promise<boolean> {
    this.calls.push(`reply-cancel:${hostKey}:${terminalId}:${replyId}`);
    const r = this.cancelReplyResult;
    if (r !== true && r !== false) {
      return Promise.reject(new RingError(r.failure));
    }
    const at = this.heldReplies.findIndex((h) => h.replyId === replyId);
    if (!r || at < 0) {
      return Promise.resolve(false);
    }
    const [h] = this.heldReplies.splice(at, 1);
    h.reject(new RingError({ kind: 'reply-refused', reason: 'cancelled', returned: true }));
    return Promise.resolve(true);
  }

  /** Reports `p` for the oldest held reply (or reply `replyId`, held or not). */
  progress(p: ReplyProgress, replyId?: string) {
    if (replyId !== undefined) {
      this.replyListeners.get(replyId)?.(p);
    } else {
      this.heldReplies[0]?.onProgress?.(p);
    }
  }

  /** Settles the oldest held sendReply. */
  releaseReply(r: 'ok' | { failure: RingFailure } = 'ok') {
    const h = this.heldReplies.shift();
    if (h) {
      if (r === 'ok') {
        h.resolve();
      } else {
        h.reject(new RingError(r.failure));
      }
    }
  }

  /** Settles a held closeTerminal. */
  releaseClose(r: 'ok' | { failure: RingFailure } = 'ok') {
    const h = this.heldClose;
    this.heldClose = null;
    if (h) {
      if (r === 'ok') {
        h.resolve();
      } else {
        h.reject(new RingError(r.failure));
      }
    }
  }

  /** Settles a held relaunch. */
  releaseRelaunch(r: boolean | { failure: RingFailure } = true) {
    const h = this.heldRelaunch;
    this.heldRelaunch = null;
    if (h) {
      if (typeof r === 'boolean') {
        h.resolve(r);
      } else {
        h.reject(new RingError(r.failure));
      }
    }
  }

  // ---- Subscriptions -------------------------------------------------------------------

  /** What the next putEntitlement does: its outcome, a failure, or `hold` (until releasePut). */
  putResult: PutOutcome | { failure: RingFailure } | 'hold' = { kind: 'stored' };
  private heldPut: { resolve: (o: PutOutcome) => void; reject: (e: unknown) => void } | null = null;
  gatewayKeys: string[] = [];
  hostedRelayUrl: string | undefined;

  putEntitlement(token: string): Promise<PutOutcome> {
    this.calls.push(`putEntitlement:${token}`);
    const r = this.putResult;
    if (r === 'hold') {
      return new Promise((resolve, reject) => {
        this.heldPut = { resolve, reject };
      });
    }
    return 'failure' in r ? Promise.reject(new RingError(r.failure)) : Promise.resolve(r);
  }

  /** Settles a held putEntitlement. */
  releasePut(r: PutOutcome | { failure: RingFailure } = { kind: 'stored' }) {
    const h = this.heldPut;
    this.heldPut = null;
    if (h) {
      if ('failure' in r) {
        h.reject(new RingError(r.failure));
      } else {
        h.resolve(r);
      }
    }
  }

  /** The registrations gatewayRequest signed, in order. */
  gatewayRequests: GatewayRequestInput[] = [];
  /** The next gatewayRequest fails like this. */
  failGatewayRequest: RingFailure | null = null;
  /** The Roster chain a registration carries; `refreshRoster` adds a version. */
  rosters: string[] = ['oro1.v1', 'oro1.v2'];
  /** What the next refreshRoster does: a failure, or nothing (it adds a version). */
  failRefreshRoster: RingFailure | null = null;
  /** Runs inside gatewayRequest, before it answers (a Forget or a new pairing meanwhile). */
  onGatewayRequest: (() => void) | null = null;

  /**
   * Signs like the core: for the Ring this phone is in, refused (`stale`) for any other. The
   * `request` is the plain JSON (tests read it back with `JSON.parse`), not base64url.
   */
  async gatewayRequest(req: GatewayRequestInput): Promise<GatewayRegistration> {
    this.calls.push(`gatewayRequest:${req.proof.type}`);
    const f = this.failGatewayRequest;
    if (f) {
      this.failGatewayRequest = null;
      throw new RingError(f);
    }
    const before = this.deviceStatus;
    this.onGatewayRequest?.();
    const st = this.deviceStatus;
    if (st.kind !== 'paired' || before.kind !== 'paired') {
      throw new RingError(before.kind === 'paired' ? { kind: 'stale', reason: 'ring-changed' } : { kind: 'not-paired' });
    }
    if (st.ring.ringId !== req.ringId || before.ring.ringId !== req.ringId || st.ring.me.signKey !== before.ring.me.signKey) {
      throw new RingError({ kind: 'stale', reason: 'ring-changed' });
    }
    this.gatewayRequests.push(req);
    const { ringId, atS, ...rest } = req;
    return {
      ringId,
      request: JSON.stringify({ v: 2, ringId, ...rest, at: atS }),
      signKey: st.ring.me.signKey,
      sig: 'sig',
      rosters: [...this.rosters],
    };
  }

  /** What noteOwnEntitlement kept, in order (`null`: dropped). */
  ownNotes: (OwnEntitlement | null)[] = [];

  async noteOwnEntitlement(ringId: string, signKey: string, e: OwnEntitlement | null) {
    this.calls.push(`noteOwnEntitlement:${e ? e.ref : 'none'}`);
    const st = this.deviceStatus;
    if (st.kind !== 'paired') {
      throw new RingError({ kind: 'not-paired' });
    }
    if (st.ring.ringId !== ringId || st.ring.me.signKey !== signKey) {
      throw new RingError({ kind: 'stale', reason: 'ring-changed' });
    }
    this.ownNotes.push(e);
    const { ownEntitlement: _old, ...rest } = this.current;
    this.emit({ ...rest, ...(e ? { ownEntitlement: e } : {}) });
  }

  async refreshRoster() {
    this.calls.push('refreshRoster');
    const f = this.failRefreshRoster;
    if (f) {
      this.failRefreshRoster = null;
      throw new RingError(f);
    }
    this.rosters = [...this.rosters, `oro1.v${this.rosters.length + 1}`];
    return this.rosters.length;
  }

  setGatewayKeys(keys: string[]) {
    this.calls.push(`setGatewayKeys:${keys.join(',')}`);
    this.gatewayKeys = [...keys];
  }

  setHostedRelayUrl(url: string) {
    this.calls.push(`setHostedRelayUrl:${url}`);
    this.hostedRelayUrl = url;
  }

  // ---- Push ------------------------------------------------------------------------------

  /** setForeground calls, in order. */
  foregroundCalls: boolean[] = [];
  pushTriggers: PushTriggers = { needsYou: true, finished: true, asksAccess: true };
  pushRevision = 1;
  pushEnrollment: PushSyncState['enrollment'];
  /** The commits setPushEnrollment took. */
  pushCommits: PushEnrollmentCommit[] = [];
  /** The next setPushTriggers fails like this. */
  failPushTriggers: RingFailure | null = null;
  /** The tap handles takePushTap resolves (taken once). */
  taps = new Map<string, PushTap>();

  setForeground(on: boolean) {
    this.calls.push(`setForeground:${on}`);
    this.foregroundCalls.push(on);
  }

  pushState(): PushSyncState {
    const st = this.deviceStatus;
    const ring = st.kind === 'paired' ? st.ring : undefined;
    return {
      ringId: ring?.ringId,
      identity: ring?.me.signKey,
      revision: this.pushRevision,
      enrollment: this.pushEnrollment,
      triggers: { ...this.pushTriggers },
      agentWords: this.agentWords,
    };
  }

  agentWords = true;

  async setAgentWords(on: boolean) {
    this.calls.push(`setAgentWords:${on}`);
    this.agentWords = on;
  }

  async setPushTriggers(t: PushTriggers) {
    this.calls.push(`setPushTriggers:${t.needsYou}:${t.finished}:${t.asksAccess ?? true}`);
    const f = this.failPushTriggers;
    if (f) {
      this.failPushTriggers = null;
      throw new RingError(f);
    }
    if (this.deviceStatus.kind !== 'paired') {
      throw new RingError({ kind: 'not-paired' });
    }
    this.pushTriggers = { ...t };
  }

  async setPushEnrollment(c: PushEnrollmentCommit) {
    this.calls.push(`setPushEnrollment:${c.blob}`);
    const s = this.pushState();
    if (c.ringId !== s.ringId || c.identity !== s.identity || c.revision !== s.revision) {
      throw new RingError({ kind: 'stale', reason: 'enrollment' });
    }
    this.pushCommits.push(c);
    this.pushRevision += 1;
    this.pushEnrollment = { registeredAtMs: Date.now(), expiresAtS: c.expiresAtS, tokenDigest: c.tokenDigest };
  }

  async clearPushEnrollment() {
    this.calls.push('clearPushEnrollment');
    this.pushRevision += 1;
    this.pushEnrollment = undefined;
  }

  takePushTap(handle: string): PushTap | undefined {
    this.calls.push(`takePushTap:${handle}`);
    const t = this.taps.get(handle);
    this.taps.delete(handle);
    return t;
  }

  // ---- Machines and Ring changes ---------------------------------------------------------

  /**
   * The Device Code check: the real rules live in the Rust core (ottiri-protocol). Default:
   * eight lowercase words separated by spaces or hyphens; another count is `invalid_code`,
   * a word with anything but a-z is `unknown_word`.
   */
  deviceCodeCheck: (text: string) => DeviceCodeCheck = (text) => {
    const words = text.trim().split(/[\s-]+/).filter(Boolean);
    if (words.length !== 8) return { ok: false, code: 'invalid_code' };
    return words.every((w) => /^[a-z]+$/.test(w)) ? { ok: true } : { ok: false, code: 'unknown_word' };
  };
  /**
   * What the next approveDeviceCode does: its result, a failure (`ring-change` with a code:
   * `uncertain` also sets `pending`), or `hold` (until releaseApprove or cancelApproval).
   */
  approveResult: ApprovedMachine | { failure: RingFailure } | 'hold' = {
    enrollmentId: 'enr-new',
    kind: 'computer',
    names: ['new-machine'],
    replacedStandalone: false,
  };
  private heldApprove: { resolve: (a: ApprovedMachine) => void; reject: (e: unknown) => void } | null = null;
  /** What the next removeMachine does: succeed, fail like this, or `hold` (until releaseRemove). */
  removeResult: 'ok' | { failure: RingFailure } | 'hold' = 'ok';
  private heldRemove: { id: string; resolve: () => void; reject: (e: unknown) => void } | null = null;
  /** Called by checkPending (a test settles the pending change or the join from here). */
  onCheckPending: (() => void) | null = null;

  checkDeviceCode(text: string): DeviceCodeCheck {
    // Never records the words.
    this.calls.push('checkDeviceCode');
    return this.deviceCodeCheck(text);
  }

  approveDeviceCode(_code: string): Promise<ApprovedMachine> {
    // The words are never recorded.
    this.calls.push('approveDeviceCode');
    const r = this.approveResult;
    if (r === 'hold') {
      return new Promise((resolve, reject) => {
        this.heldApprove = { resolve, reject };
      });
    }
    return this.settleApprove(r);
  }

  private settleApprove(r: ApprovedMachine | { failure: RingFailure }): Promise<ApprovedMachine> {
    if ('failure' in r) {
      if (r.failure.kind === 'ring-change' && r.failure.code === 'uncertain') {
        this.emit({ ...this.current, pending: { kind: 'approve', selfRemoval: false } });
      }
      return Promise.reject(new RingError(r.failure));
    }
    return Promise.resolve(r);
  }

  /** Settles a held approveDeviceCode. */
  releaseApprove(r: ApprovedMachine | { failure: RingFailure }) {
    const h = this.heldApprove;
    this.heldApprove = null;
    h && this.settleApprove(r).then(h.resolve, h.reject);
  }

  cancelApproval() {
    this.calls.push('cancelApproval');
    const h = this.heldApprove;
    this.heldApprove = null;
    h?.reject(new RingError({ kind: 'ring-change', code: 'cancelled' }));
  }

  removeMachine(enrollmentId: string): Promise<void> {
    this.calls.push(`removeMachine:${enrollmentId}`);
    const r = this.removeResult;
    if (r === 'hold') {
      return new Promise((resolve, reject) => {
        this.heldRemove = { id: enrollmentId, resolve, reject };
      });
    }
    return this.settleRemove(enrollmentId, r);
  }

  private settleRemove(id: string, r: 'ok' | { failure: RingFailure }): Promise<void> {
    if (r !== 'ok') {
      if (r.failure.kind === 'ring-change' && r.failure.code === 'uncertain') {
        const m = this.current.machines?.find((x) => x.enrollmentId === id);
        this.emit({ ...this.current, pending: { kind: 'remove', targetName: m?.name, selfRemoval: !!m?.isMe } });
      }
      return Promise.reject(new RingError(r.failure));
    }
    const m = this.current.machines?.find((x) => x.enrollmentId === id);
    if (m?.isMe) {
      // This phone removed itself: unpaired without a notice, its local state gone.
      this.leaveRing();
    } else {
      this.emit({ ...this.current, machines: this.current.machines?.filter((x) => x.enrollmentId !== id) });
    }
    return Promise.resolve();
  }

  /** Settles a held removeMachine. */
  releaseRemove(r: 'ok' | { failure: RingFailure } = 'ok') {
    const h = this.heldRemove;
    this.heldRemove = null;
    h && this.settleRemove(h.id, r).then(h.resolve, h.reject);
  }

  checkPending() {
    this.calls.push('checkPending');
    this.onCheckPending?.();
  }

  dismissOutcome() {
    this.calls.push('dismissOutcome');
    if (this.current.outcome) {
      const { outcome: _shown, ...rest } = this.current;
      this.emit(rest);
    }
  }

  subscribe(cb: (s: Snapshot) => void) {
    this.subs.add(cb);
    return () => {
      this.subs.delete(cb);
    };
  }

  dispose() {
    this.calls.push('dispose');
    this.subs.clear();
    this.chats.clear();
    if (this.live) {
      this.live.open = false;
    }
  }
}
