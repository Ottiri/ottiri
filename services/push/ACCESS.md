# Access: grants without a purchase

A Ring on a Hosted Relay needs a routing pass. This is how it gets one without a phone and without a store: the owner hands out **access codes**, for a limited time or for life. The first Ring that enters a code has it.

The apps use `relay.ottiri.com` and `push.ottiri.com` by default.

## Terms

- **Grant**: one line in the owner's list. It has a label ("Alex"), a length (seconds, or `null` for life) and at most one Ring.
- **Code**: what a person types. `OTT-XXXX-XXXX-XXXX-XXXX`, 16 characters of Crockford base32 (no I, L, O, U), so 80 random bits. Made by the owner's app. Compared without case, white space (ASCII) and `-`; `I` and `L` read as `1`, `O` as `0`. The `OTT` is part of it. Canonical form: `OTT` and the 16 characters, upper case, no dashes. The cases are in `test/vectors/ottiri-access-v1.json`, with the signed requests.
- **Owner Ring**: the Ring that entered the owner code. It has access for life, and its Desktops manage the grants. The Worker holds only `OWNER_CODE_HASH`, b64u SHA-256 of the canonical owner code. Entering the owner code in another Ring moves ownership there: that is also the recovery after a lost Ring. The old owner Ring then has only what it entered by other codes. `npm run owner-code` makes a code and its hash. A new hash changes who can become the owner, not who is.

  Ownership only moves forward: the server keeps the `at` of the request that set it. The owner code from another Ring with an `at` that is not later is refused (`409 owner_changed`), so a request that arrives late does not take ownership back. A person who means it enters the code again, which makes a new request. If the clock of the present owner's computer was ahead, that can take up to 5 minutes.

## `POST /v2/access`

```
body    = { "request": "<b64u of the UTF-8 JSON below>", "signKey", "sig": "<b64u Ed25519>", "rosters": ["oro…", …] }
request = { "v": 1, "ringId", "at": <Unix s>, "op": {…} }
sig     = Ed25519(signKey, ASCII("ottiri-access-v1\n") || ASCII(body.request))
```

Parsing, time window, signature and Roster chain follow `/v2/register`, with the same errors. `signKey` must be a member with role `desktop` of the chain's newest version (`403 not_a_member`). A phone keeps using `/v2/register` with proof `grant` or `hosted`; a Ring's grant counts there too. A Ring in the operator's `GRANTS` with tier `hosted` gets a pass here as well; the better of the two counts.

The checks run in this order:

1. The number of requests from this address (`429 rate_limited`), before the body is read.
2. The body, the time window, the signature.
3. What the chain says about itself: its first token names `ringId` and is signed by the key the Ring id is made of, and its last token lists `signKey` as a Desktop. If not: `roster_invalid`, `ring_mismatch` or `not_a_member`. This reads two tokens and nothing stored, so somebody who only knows a Ring's id learns nothing about that Ring.
4. What needs no verified chain: a Ring without access gets `no_access`, a Ring that is not the owner `not_owner` and an unusable code its error, also when the chain would be refused.
5. The chain, in full, against the Ring's pin. Only here can `roster_stale` and `roster_conflict` come, with `pinned`.

The body holds strings and the one list of Roster tokens, nothing else, and no backslash escapes (no field needs one). Anything else is `bad_request`. It may be 4 MiB: the chain only grows, and 300 versions are about 2.7 MB.

| `op` | Who | Effect |
|---|---|---|
| `{"type":"pass"}` | any Desktop | A fresh pass for this Ring |
| `{"type":"redeem","code"}` | any Desktop | Gives the code's grant to this Ring, then answers like `pass`. The same Ring may repeat it: nothing changes. `code` is what was typed, at most 64 characters; what is no access code at all is `code_unknown` |
| `{"type":"list"}` | owner | |
| `{"type":"create","id","label","length","code"}` | owner | `id`: 16 random bytes b64u, made by the app. The same request again changes nothing, also after the grant was renamed or used. After a `delete` it is `grant_conflict` for an hour, so a late repetition cannot bring the grant back |
| `{"type":"set","id","label"?,"length"?,"endsAt"?}` | owner | At least one of the three. `length` only while unused, `endsAt` (Unix s or `null`) only once used; not after `revoke`. A later `endsAt` opens an ended grant again |
| `{"type":"revoke","id"}` | owner | Ends it now. A pass already on the Relay lasts at most 7 days. An ended or revoked grant stays as it is |
| `{"type":"delete","id"}` | owner | Removes an unused, ended or revoked line. A grant in use must be revoked first |

`pass` and `redeem` answer

```json
{ "access": { "owner": false, "endsAt": 1798761600 }, "pass": { "ringId": "…", "token": "oet1.…", "expiresAt": 1767830400 } }
```

`endsAt: null` is for life. The pass ends at `min(endsAt, now + 7 d)`, names `grant:ring:<ringId>` and is put on the Relay by the Desktop. Every owner operation answers

```json
{ "grants": [ { "id", "label", "state": "unused" | "active" | "ended" | "revoked", "length", "createdAt", "code"?, "ringId"?, "redeemedAt"?, "endsAt"? } ] }
```

newest first. `code` (with its dashes) is there only while unused; after use or `revoke` the server keeps its hash. `ringId`, `redeemedAt` and `endsAt` are there once used.

A time-limited code entered while the Ring still has time starts when that time ends. When the owner gives an earlier grant of that Ring another end, or revokes it, the grants still waiting behind it move with it: no gap, no overlap, no lost time. A date set with `endsAt` stays where it is. A Ring with access for life refuses a code (`already_lifetime`), so it is not wasted.

When a Ring that has grants waiting gets a grant for life (the owner sets one of its grants to life, or it enters a code for life), the waiting grants keep their whole time. It begins when the last grant for life ends. Until then the list shows them as `active`, with the `endsAt` they would have if they began now, so that value moves with each answer. A grant that was already running runs on. Ownership does not keep waiting time: while a Ring is the owner, its other grants run and wait as if it were not.

Limits: label 1 to 60 characters without control characters, length 1 day to 10 years (86400 to 315619200 s, which is 3653 days), `endsAt` up to the end of the year 9999, 1000 grants, ended and revoked ones included.

Within the 5-minute window a request sent again is carried out again, like a new one.

| HTTP | code | When |
|---|---|---|
| 402 | `no_access` | This Ring has no grant, or it ended or was revoked |
| 409 | `owner_changed` | The owner code, in a request signed before (or in the same second as) the one that made another Ring the owner. Enter it again |
| 404 | `code_unknown` | No such code, or it was revoked or deleted |
| 409 | `code_used` | Another Ring has it |
| 409 | `already_lifetime` | The Ring has access for life. The code stays unused |
| 403 | `not_owner` | An owner operation from another Ring |
| 404 | `grant_unknown` | No grant with this `id` (`set`, `revoke`, `delete`) |
| 409 | `grant_conflict` | `create` with a known `id` or code but other content, with the owner code, or with the `id` of a grant just deleted; `set` or `delete` in the wrong state |
| 409 | `too_many_grants` | The list is full. Delete some first |
| 429 | `rate_limited` | More than about 60 requests in a minute from this address, `/v2/register` included. `Retry-After` is in seconds |
| 503 | `storage_busy` | The list of grants cannot be read or changed now. Send the request again. It never means that the Ring has no access |

When the list cannot be read, a Ring in the operator's `GRANTS` still gets its pass. `owner` is then `false`, whoever the owner is.

## A removed computer, and a Ring that is locked out

The server learns that a Desktop was removed only when a member of the Ring sends the new Roster. The app therefore asks right after each change of the Roster, and tries again until it was heard. Until then the removed Desktop can still use `/v2/access`, in the owner Ring also to manage the grants. It can also sign a Roster of its own from the version before its removal. If the server sees that one first, it follows it, and the real Ring gets `409 roster_conflict` for every request: it is locked out.

For the owner Ring:

1. If somebody else may know the owner code, first make a new one (`npm run owner-code`), set `OWNER_CODE_HASH`, wait 5 minutes and use the new one below. Otherwise whoever knows the old one can keep taking ownership back.
2. Create a new Ring and enter the owner code there. Ownership moves to it with all grants (when clocks are wrong, after up to 10 minutes), and the old Ring, the removed Desktop included, can no longer manage them. This needs no change on the server.
3. Look through the list, and revoke what you did not create.

For any Ring, the operator can put the real Roster back with `ROSTER_ANCHORS` ([README](README.md), "Operator recovery"). For another person's Ring it is simpler to revoke the grant and hand out a new code for a new Ring.

## Phones

`/v2/register` and `/v1/push` read the Ring's grant on every use, so a revoked grant stops registration, push and renewal at once. For a grant for life `/v2/register` answers `"lifetime": true`, and `entitledUntil` is 10 years from now, because existing clients need a number there. Show no date when `lifetime` is there.
