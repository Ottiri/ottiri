// The RingClient the screens use under the App lock: while the app is locked it sends
// nothing a user would have sent (input, a new chat, a resume, Close, Relaunch, Startup
// Parameters and their offered list, a rename, a Project's change, a role, a rights change, a Permission
// Prompt answer, a Chat View reply, Forget, a new timeout, a favourite, adding a machine,
// removing one) nor reads usage from a
// Host (nobody sees it under the cover), and marks nothing read (nobody saw it under the
// cover). A refused request fails `stale` ("nothing was sent"); a refused input returns
// false. Everything else passes through. The check happens at the call, so a handler that
// started before the lock and resumes after it is refused too.
//
// A push setting (the triggers, an enrollment, turning push off) is refused while locked too;
// the push sync itself runs outside the lock on the unguarded client (src/push), as the
// subscription refresh does. A tap's handle resolves while locked: the Chat View opens under
// the cover.
//
// putEntitlement, gatewayRequest, noteOwnEntitlement and refreshRoster (and the gateway keys
// and the Hosted Relay URL) pass through while locked: a subscription's renewal registers
// this phone at the Push Gateway (the core signs that one request and nothing else) and puts
// the Ring's routing pass on the Relay. It sends nothing to a Host and shows no Ring data.
// What the owner starts (Buy, Restore, Manage) is refused by the gateway controller.
import { RingError, type RingClient } from '../ring/types';

const refused = () => new RingError({ kind: 'stale', reason: 'locked' });

export function lockGuardedClient(c: RingClient, locked: () => boolean): RingClient {
  const guard =
    <A extends unknown[], R>(f: (...a: A) => Promise<R>) =>
    (...a: A): Promise<R> =>
      locked() ? Promise.reject(refused()) : f(...a);
  return {
    status: () => c.status(),
    snapshot: () => c.snapshot(),
    parseOffer: (text) => c.parseOffer(text),
    pair: guard((offer, name) => c.pair(offer, name)),
    cancelPairing: () => c.cancelPairing(),
    connect: () => c.connect(),
    refresh: guard(() => c.refresh()),
    disconnect: () => c.disconnect(),
    forget: guard(() => c.forget()),
    markRead: (h, t, at, id) => {
      if (!locked()) {
        c.markRead(h, t, at, id);
      }
    },
    noticeSeen: (h, t, notice, done) => {
      if (!locked()) {
        c.noticeSeen(h, t, notice, done);
      }
    },
    acknowledgeInput: guard((h, t, id, epoch) => c.acknowledgeInput(h, t, id, epoch)),
    openChat: (h, t, cb) => c.openChat(h, t, cb),
    listProjects: (h, signal) => c.listProjects(h, signal),
    startChat: guard((req) => c.startChat(req)),
    lastChatHost: () => c.lastChatHost(),
    listPastSessions: (h, cwd, before, signal) => c.listPastSessions(h, cwd, before, signal),
    resumeSession: guard((req) => c.resumeSession(req)),
    openArtifact: guard((h, artifact) => c.openArtifact(h, artifact)),
    artifactProgress: (h, artifact, name) => c.artifactProgress(h, artifact, name),
    stopArtifact: (h, artifact) => c.stopArtifact(h, artifact),
    dismissArtifact: guard((h, artifact, version) => c.dismissArtifact(h, artifact, version)),
    deleteArtifact: guard((h, artifact) => c.deleteArtifact(h, artifact)),
    readUsage: guard((h, read, signal) => c.readUsage(h, read, signal)),
    favourites: () => c.favourites(),
    setFavourite: guard((fav, on) => c.setFavourite(fav, on)),
    appLockAfterS: () => c.appLockAfterS(),
    setAppLockAfterS: guard((s) => c.setAppLockAfterS(s)),
    openLive(h, t, cb) {
      const live = c.openLive(h, t, cb);
      return {
        input: (s, id, epoch) => !locked() && live.input(s, id, epoch),
        resize: (cols, rows) => live.resize(cols, rows),
        close: () => live.close(),
      };
    },
    closeTerminal: guard((h, t, epoch, persistent) => c.closeTerminal(h, t, epoch, persistent)),
    persistTerminal: guard((h, t, on, epoch) => c.persistTerminal(h, t, on, epoch)),
    moveTerminal: guard((h, t, project, epoch) => c.moveTerminal(h, t, project, epoch)),
    setRole: guard((h, t, role, epoch) => c.setRole(h, t, role, epoch)),
    projectsAt: (h, folders, signal) => c.projectsAt(h, folders, signal),
    checkProjectName: (text) => c.checkProjectName(text),
    createProject: guard((name) => c.createProject(name)),
    changeProject: guard((change) => c.changeProject(change)),
    relaunch: guard((h, t, skip, epoch) => c.relaunch(h, t, skip, epoch)),
    applyStartupParameters: guard((h, t, list, sid, epoch, op) => c.applyStartupParameters(h, t, list, sid, epoch, op)),
    // Withdrawing sends nothing: always allowed (the lock itself withdraws).
    beginStartupParameters: () => c.beginStartupParameters(),
    cancelStartupParameters: (op) => c.cancelStartupParameters(op),
    checkStartupParameter: (text) => c.checkStartupParameter(text),
    addOfferedParameters: guard((agent, entries) => c.addOfferedParameters(agent, entries)),
    removeOfferedParameter: guard((agent, entry) => c.removeOfferedParameter(agent, entry)),
    checkTerminalName: (text) => c.checkTerminalName(text),
    renameTerminal: guard((h, t, name, epoch) => c.renameTerminal(h, t, name, epoch)),
    // A rights change (Agent access) is refused while locked, a withdrawal always passes.
    changeRights: guard((h, holder, change, basis, op) => c.changeRights(h, holder, change, basis, op)),
    beginRightsChange: (h, t, change) => c.beginRightsChange(h, t, change),
    cancelRightsChange: (op) => c.cancelRightsChange(op),
    answerPrompt: guard((h, t, prompt, option, epoch) => c.answerPrompt(h, t, prompt, option, epoch)),
    stopAgent: guard((h, t, at, epoch) => c.stopAgent(h, t, at, epoch)),
    agentCommands: guard((h, t) => c.agentCommands(h, t)),
    sendReply: guard((h, t, text, epoch, photo, id, replyId, onProgress) =>
      c.sendReply(h, t, text, epoch, photo, id, replyId, onProgress),
    ),
    newReplyId: () => c.newReplyId(),
    cancelReply: guard((h, t, replyId) => c.cancelReply(h, t, replyId)),
    putEntitlement: (token) => c.putEntitlement(token),
    gatewayRequest: (req) => c.gatewayRequest(req),
    noteOwnEntitlement: (ringId, signKey, e) => c.noteOwnEntitlement(ringId, signKey, e),
    refreshRoster: () => c.refreshRoster(),
    setGatewayKeys: (keys) => c.setGatewayKeys(keys),
    setHostedRelayUrl: (url) => c.setHostedRelayUrl(url),
    setForeground: (on) => c.setForeground(on),
    pushState: () => c.pushState(),
    setPushTriggers: guard((t) => c.setPushTriggers(t)),
    setAgentWords: guard((on) => c.setAgentWords(on)),
    setPushEnrollment: guard((e) => c.setPushEnrollment(e)),
    clearPushEnrollment: guard(() => c.clearPushEnrollment()),
    checkDeviceCode: (text) => c.checkDeviceCode(text),
    approveDeviceCode: guard((code) => c.approveDeviceCode(code)),
    cancelApproval: () => c.cancelApproval(),
    removeMachine: guard((id) => c.removeMachine(id)),
    // Try again only checks an outcome (nothing is sent again); a shown outcome is dismissed.
    checkPending: () => c.checkPending(),
    dismissOutcome: () => c.dismissOutcome(),
    takePushTap: (handle) => c.takePushTap(handle),
    subscribe: (cb) => c.subscribe(cb),
    dispose: () => c.dispose(),
  };
}
