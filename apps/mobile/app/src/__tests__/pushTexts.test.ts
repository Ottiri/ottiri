import Constants from 'expo-constants';
import { appName, pushTexts } from '../push/texts';
import { strings } from '../strings';

describe('notification templates', () => {
  it('every template has its placeholders; agent names come from strings.agentName', () => {
    const t = pushTexts('Ottiri');
    expect(t.needsYou).toContain('{agent}');
    expect(t.finished).toContain('{agent}');
    expect(t.body).toContain('{project}');
    expect(t.bodyWithTitle).toContain('{project}');
    expect(t.bodyWithTitle).toContain('{title}');
    expect(t.moreNeedYou).toContain('{count}');
    expect(t.moreNeedYou).toContain('{host}');
    // An access request: its own title and Android channel.
    expect(t.asksAccess).toBe('{agent} asks for access');
    expect(t.channelAsksAccess).toBe('Access requests');
    expect(t.agentClaude).toBe(strings.agentName.claude);
    expect(t.agentCodex).toBe(strings.agentName.codex);
    // The public versions name no agent, Project or Host.
    for (const s of [t.publicTitle, t.publicBody, t.dropped]) {
      expect(s).not.toMatch(/\{/);
      expect(s).not.toContain(strings.agentName.claude);
    }
    for (const s of Object.values(t)) {
      expect(s.length).toBeGreaterThan(0);
    }
  });

  it("the public title is the app's display name from the app config", () => {
    expect(pushTexts('Some Name').publicTitle).toBe('Some Name');
    expect(appName()).toBe(Constants.expoConfig?.name ?? '');
    expect(pushTexts().publicTitle).toBe(appName());
  });
});
