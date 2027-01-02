# Notices

What a Host tells the user about its sessions, what a device does with it, and how Hosts follow the
letters of agents. The decision is ADR-0021, the types are in `src/notice.rs`, and
`testdata/notice.json` has an example of each.

## 1. What a device does

A Host that lists the capability `notice` lists notices with each Terminal:

```json
{"terminal":"…", "notices":[{"id":"<uuid>","kind":"finished","at":1798800000000,"worked":2,"tookMs":2280000}],
 "waitsFor":{"name":"Programmer","more":1}}
```

- The oldest notice comes first. Of `needed` there can be up to five: each thing that an agent needs the
  user for stands for itself, and goes with an answer to that session or with its own `done` (section 2).
  Of every other kind there is at most one.
- **A notification stands for each notice that is listed and not `seen`.** When one is `seen`, or not
  listed any more, its notification goes, on every device. Nothing else brings or removes one: with
  `notice`, a device does not work out from `agentStatus` what to announce.
- An id is announced once. It stays the same after a restart of the Host and on a new connection, so a
  device remembers which it has announced.
- `needed`, `question` and `access` are marked in the list and the Inbox while they are listed, also
  when they are `seen`. A `finished` that is not `seen` is the mark "ready".
- `no-news` and `still-going` make no sound.
- `waitsFor` is listed while the session has nothing to do and what the user asked for is still open
  elsewhere. The session is then not ready. Its `text` is what the agent said about the result already:
  the row shows it, and no notification comes before the end.
- A notice of a kind that the device does not know is left out (`notice::lenient_list`).

| `kind` | Text, with the name of the session |
|---|---|
| `question` | "Tester needs your input", with `for`: "for Import" below it |
| `question` of a session of Pi | "Tester", below it "Pi is waiting for your input"; without a name of its own only that |
| `access` | "Tester asks for access" |
| `needed` | "Import needs you", below it `text` |
| `finished` with `text` | "Import", below it `text` |
| `finished` | "Import: work finished" |
| `finished` with `text` and `textAt` | "Import: work finished", below it "14:30: " and `text` |
| `finished` with `why` and `who` | "Import: work finished, but Tester was closed before" (`closed`), "… but Tester reported an error" (`failed`), "… but Tester was restarted" (`restarted`), "… but Tester could not be checked" (`unchecked`) |
| `stopped` | "Import stopped", below it the reason from `why` |
| `no-news` | "Import: no news for 30 minutes", below it "Waiting for Tester"; with `why` = `offline`: "Import: no news from Tester" |
| `still-going` | "Import: still going after 2 hours" |

`more` counts further sessions than `who` ("Tester and 1 more"). The `name` of a session in `for`, `who` and
`waitsFor` is the one that the user gave it, else that of its role ("Programmer"), else that of its agent
("Codex"), and never an automatic title: that can be words of the conversation. One that the device is not
shown has no name: "another agent".

## 2. Seen

```json
{"t":"notice.seen","id":7,"terminal":"<uuid>","notice":"<uuid>"}              → {"t":"res","id":7,"ok":null}
{"t":"notice.seen","id":8,"terminal":"<uuid>","notice":"<uuid>","done":true}  → {"t":"res","id":8,"ok":null}
```

- A Desktop and a Mobile send it to the Host of the session, only when its `hello` lists `notice`.
- From a Desktop on the Host's own computer it needs a person, like a grant of Control: a process inside a
  Terminal is refused `person_only`.
- It means: the session was open in front of the user, they tapped the notification, or they answered.
  That it was delivered, swiped away or scrolled past does not count.
- `done`: the user says that what the agent `needed` is dealt with. That one notice then goes, and the work
  counts as waiting for the user until the last one is gone. Every other
  kind goes when its cause does, and `done` is the same as seen there.
- The Host marks the notice, keeps that over a restart and sends the new list to every device.
- It is about this notice only and never clears a newer one. An id that the Host does not list any more
  is answered with `ok`, so a device can repeat it. Without a connection the device keeps it and sends it
  later. It gives up when the Host answers that it does not know the Terminal.

## 3. Push

`PUSH.md`, section 2, has the fields. The capabilities in the hello of a Mobile decide what it gets:

- `push.notice`: it reads `notice`, `others`, `seen` and the statuses `stopped` and `note`.
- `push.seen`: it also takes a push with the status `seen`, which shows nothing and only removes. Only an
  app that can do this without showing a text says so: on Android, not on an iPhone.

## 4. Words of an agent

`agent.op` `{"op":"notify","args":{"kind":"needed","text":"Please accept the licence in Xcode."}}`, from an
agent Terminal on its own Host, answered with `{"told":"user"}`, `"user-at-the-end"`, `"manager"`, `"manager-and-user"` or `"asker"`. At
most 200 characters, else `too_large`, so that the agent shortens it itself. Line breaks become spaces.
More than 5 in a minute are `rate_limited`.

- `needed` always reaches the user at once. The notice stays until they write to that session or say `done`
  (section 2).
- `done` is for the user when they asked this session, or started it and no project manager looks after it.
  It waits until all is over. For a session of a project manager it goes into the note to that one. What
  only another agent asked for is told to nobody (`asker`): that one reads the answer. `told` says which.

## 5. Letters and receipts

A **letter** is a message that Ottiri delivers for an agent. The Host that sends it makes the id and
writes it down first. It travels as `letter` in `send`, `open` and `open-on`, and the receiving Host
answers with the same `letter` in `Sent` or `Opened` when it keeps a receipt. An id counts once: the same
one again is refused with `reply_lost` and types nothing.

`peer.op` without a `caller` carries `{"op":"receipts","args":{"letters":["<uuid>", …]}}`, at most 64:

```json
{"receipts":[
  {"letter":"…a","state":"ended","session":{"terminal":{"terminal":"…"},"name":"Programmer"},
   "sent":[{"letter":"…b"},{"letter":"…c","host":"<sign key>"}]},
  {"letter":"…d","state":"unknown"}]}
```

- A receipt is an answer to a question and is never sent by itself. It has no text of a conversation.
- `sent` only grows, also after `ended`: a session can read one letter in two turns. A `host` that is
  absent is the Host that answers.
- `held`: the letter still waits for a free input. `back`: it waited and was not typed, for this reason
  (as in `term.reply`). The Host of the sender asks for a letter that waits until neither is so, and
  tells the sender what came back. An older Host says neither; then nobody is told.
- `pending`: one of `sent` can still come back, or its sender is still to be told that it did. The
  request is not over, as long as that Host answers.
- A Host says `reading` of a letter as long as something that came out of it is still on its way to another
  Host: that one cannot know it yet.
- A letter is dealt with when it is `ended`, `returned` or `unknown` and everything in `sent` is. `lost`
  closes the letter itself but not what is in `sent`, and is named at the end unless the session goes on
  with it (`reading` again) or got another letter for it. Every Host but the one that has the request only
  answers: that one goes from letter to letter.
- `unknown` for a letter that had another state before means that the Host lost its record: unchecked, not
  "never arrived".
- Each Host of the Ring may ask for a letter that it can name. The ids are random, and only the sender's
  Host and those that it told have them: the Host of the request asks C for what B sent there.
- A Host that sent a letter to an older one answers for it itself: in `sent` it stands without a `host`,
  and its receipt names the `session` with the `host` that it is on. It is `lost` with `unchecked` in the
  end, because nobody can see what that session passed on.

## 6. Versions

| | |
|---|---|
| Older Desktop or Mobile | It ignores `notices`. The Host sets `quiet` while an end is not for the user, and sends the push statuses `needs-you` and `finished` at the right moment |
| Older Host, newer device | No capability `notice`: the device decides from `agentStatus` and `quiet` as before, and sends no `notice.seen` |
| Older Host that gets a letter | It ignores `letter` and answers without it. The sender follows the `reply` with `wait`, and does not see what that session passes on |
| Older Host that is asked | It refuses `receipts` with `bad_request: invalid peer.op…`, as each operation that it does not know |
