"""Linux only: Artifacts of the real Claude, Codex and Pi CLIs, with a model on this machine.

`agents`: each makes a page with its Ottiri tool and prints the link. A click opens it, and what the
page sends reaches the agent. `panel`: the tab beside the terminal, a new version, the Conversation,
and deleting. What the desktop would open in the browser is written down and asked for here."""
import argparse
import json
from pathlib import Path
import re
import tempfile
import time
import urllib.request
import uuid

from conversation import Sessions
from links import Opened, follow
from workspace import ARTIFACTS, Desk, cell, folders

PUBLISH = 'ottiri_artifact_publish'


class Page:
    """An Artifact as the browser gets it."""

    def __init__(self, url):
        assert re.fullmatch(r'http://127\.0\.0\.1:\d+/open/[0-9a-f]{32}', url), url
        with urllib.request.urlopen(url, timeout=10) as answer:
            self.bar, self.shell = answer.url, answer.read().decode()
        self.origin = url[:url.index('/open/')]

    def ask(self, path, body=None):
        data = None if body is None else json.dumps(body).encode()
        request = urllib.request.Request(self.bar + path, data, {'Origin': self.origin})
        with urllib.request.urlopen(request, timeout=30) as answer:
            return json.load(answer)

    def content(self):
        with urllib.request.urlopen(self.origin + self.ask('state')['page'], timeout=10) as answer:
            return answer.read().decode()

    def send(self, text):
        id = str(uuid.uuid4())
        answer = self.ask('send', {'reply': id, 'version': self.ask('state')['version'], 'text': text})
        assert 'error' not in answer, answer
        return lambda: self.ask(f'state?reply={id}')['reply']['state']


def start(desk, tmp, commands, answers):
    project, = folders(tmp, 'riverbank')
    talks = Sessions(desk, project, answers, commands)
    # Claude would look for the tool first; the model here cannot.
    desk.env['ENABLE_TOOL_SEARCH'] = 'false'
    settings = tmp/'home/.claude/settings.json'
    kept = json.loads(settings.read_text())
    kept['permissions']['allow'] = ['mcp__ottiri']
    settings.write_text(json.dumps(kept))
    return project, talks, Opened(desk, tmp)


def click_link(desk, opened, what, column=30):
    """Where the answer is differs. The first row of it from below that opens counts."""
    before = opened.seen
    for row in reversed(range(36)):
        follow(desk, *cell(column, row))
        time.sleep(.2)
        if len(opened.read()) > before:
            break
    return opened.next(what)


def agents(desk, tmp):
    page = tmp/'page'
    page.mkdir()
    (page/'index.html').write_text('<!doctype html><title>A plan</title><h1>Plan</h1><script src="x.js"></script>')
    (page/'x.js').write_text('1')
    _, talks, opened = start(desk, tmp, {'a page for': (PUBLISH, {'path': str(page), 'title': 'The plan'})},
                             {'after a tool': 'Here it is: {link}'})
    desk.open()
    for tabs, name in ((1, 'claude'), (2, 'codex'), (3, 'pi')):
        id = talks.begin(tabs)
        time.sleep(6)
        desk.xd('type', '--delay', 8, '--', f'make a page for {name}')
        desk.xd('sleep', '.6', 'key', 'Return')
        talks.until(lambda: talks.info(id).get('artifacts'), f'{name} makes an Artifact')
        talks.until(lambda: talks.info(id).get('agentStatus') == 'finished', f'{name} is done')
        time.sleep(1.5)
        desk.shot(f'{name}-link')
        shown = Page(click_link(desk, opened, f'the Artifact of {name}'))
        state = shown.ask('state')
        assert (state['title'], state['version']) == ('The plan', 1), state
        assert '<h1>Plan</h1>' in shown.content()
        now = shown.send(f'/plan B, says {name}')
        talks.until(lambda: talks.prompts(f'/plan B, says {name}') == 1, f'{name} gets the text')
        talks.until(lambda: now() == 'sent', f'the page of {name} knows')
        assert talks.prompts('From your Artifact "The plan" (version 1, ottiri://artifact/') >= 1
        desk.shot(f'{name}-sent')
        print(f'PASS: {name} makes an Artifact, a click opens it, and its answer comes back')


def panel(desk, tmp):
    page = tmp/'page.html'
    page.write_text('<h1>one</h1>')
    _, talks, opened = start(desk, tmp, {'a page': (PUBLISH, {'path': str(page), 'title': 'First page'}),
                                         'other one': (PUBLISH, {'path': str(page), 'title': 'A second page with a long name for a narrow panel'})},
                             {'after a tool': 'Here it is: {link}'})
    desk.open()
    id = talks.begin(1)
    time.sleep(6)
    for said, count in (('make a page', 1), ('and the other one', 2)):
        desk.xd('type', '--delay', 8, '--', said)
        desk.xd('sleep', '.6', 'key', 'Return')
        talks.until(lambda: len(talks.info(id).get('artifacts', [])) == count, said)
        talks.until(lambda: talks.info(id).get('agentStatus') == 'finished', said)
        time.sleep(1)
    desk.shot('count')
    desk.xd('key', 'ctrl+shift+m', 'sleep', '1.2')
    desk.shot('conversation')
    opens = []
    # The link is one line of the last answer.
    for y in range(780, 200, -9):
        desk.click(560, y)
        time.sleep(.12)
        if len(opened.read()) > opened.seen:
            opens.append(opened.next('the link in the Conversation'))
            break
    assert Page(opens[0]).ask('state')['title'].startswith('A second page')
    print('PASS: the link in the Conversation opens with a click')

    window = desk.windows()[0]
    desk.click(*ARTIFACTS)
    time.sleep(.8)
    desk.shot('panel')
    desk.xd('key', 'Down', 'sleep', '.2', 'key', 'Down', 'sleep', '.2', 'key', 'Return')
    first = Page(opened.next('a row of the panel'))
    assert first.ask('state')['title'] == 'First page'
    assert talks.info(id)['artifacts'], 'still there'
    desk.xd('key', 'Delete')
    talks.until(lambda: len(talks.info(id)['artifacts']) == 1, 'one is deleted')
    assert talks.info(id)['artifacts'][0]['title'].startswith('A second')
    away = first.ask('state')['away']
    assert 'deleted' in away, away
    time.sleep(.5)
    desk.shot('deleted')
    print('PASS: the tab lists, opens and deletes')
    desk.xd('windowsize', '--sync', window, 720, 560, 'sleep', 1)
    desk.shot('small')
    desk.xd('key', 'Down', 'sleep', '.2', 'key', 'Delete')
    talks.until(lambda: not talks.info(id).get('artifacts'), 'both are deleted')
    time.sleep(.5)
    desk.shot('empty')
    print('PASS: an empty tab says how one is made')


def main():
    parts = {'agents': agents, 'panel': panel}
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('part', choices=parts)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='oa-', dir='/tmp', ignore_cleanup_errors=True) as tmp:
        desk = Desk(Path(tmp), args.viewer.resolve(strict=True), args.daemon.resolve(strict=True), args.shots)
        try:
            parts[args.part](desk, Path(tmp))
        except BaseException:
            desk.shot('failed')
            raise
        finally:
            desk.close()


if __name__ == '__main__':
    main()
