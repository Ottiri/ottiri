import { chatRoute, newChatRoute, projectRoute, terminalViewAvailable, terminalViewRoute } from '../ui/routes';

describe('Terminal routes', () => {
  it('both views share the prefix and encode their parts', () => {
    expect(chatRoute('a/b', 'id 1')).toBe('/terminal/a%2Fb/id%201');
    expect(terminalViewRoute('k', 't')).toBe('/terminal/k/t/raw');
  });

  it('the Terminal View is there', () => {
    expect(terminalViewAvailable).toBe(true);
  });
});

describe('Project and new chat routes', () => {
  const parse = (route: string) => new URL(`x://app${route}`);

  it('projectRoute round-trips a path with "/", spaces and "#"', () => {
    const path = '/home/me/my project #2/a&b=c?d';
    const name = 'my project #2';
    const u = parse(projectRoute('k/+=', path, name));
    expect(u.pathname).toBe(`/project/${encodeURIComponent('k/+=')}`);
    expect(decodeURIComponent(u.pathname.split('/')[2])).toBe('k/+=');
    expect(u.searchParams.get('path')).toBe(path);
    expect(u.searchParams.get('name')).toBe(name);
    expect(u.hash).toBe('');
  });

  it('newChatRoute carries the Host and the Project when given', () => {
    expect(newChatRoute()).toBe('/new');
    expect(newChatRoute('k')).toBe('/new?host=k');
    const u = parse(newChatRoute('k+1', '/p/a b#c'));
    expect(u.searchParams.get('host')).toBe('k+1');
    expect(u.searchParams.get('path')).toBe('/p/a b#c');
  });
});
