# Push and a hosted Relay are the only paid services, verified by one Push Gateway

Notifications on a closed phone need APNs or FCM, whose credentials belong to the app's publisher, so a self-hosted Relay cannot send them itself. The project runs one Push Gateway that holds those credentials. Users pay for services the project runs, never for features in the code:

- **Free**: self-hosted Relay, everything in the apps; notifications only while the app is open.
- **Push**: adds push notifications.
- **Hosted**: adds the Relay that the project runs.

The gateway verifies store purchases (StoreKit, Play Billing), but the phone app sells none yet. Access comes from Grants, which a Ring gets with an [access code](../../services/push/ACCESS.md). The gateway has no accounts. Payloads are sealed to the phone (ADR-0009), so it learns only that some device was woken.

## Who is entitled

The Relay's source is open, and nobody may get push or Hosted routing without paying or being granted. So a credential that can be handed on must not carry the entitlement:

- **Push belongs to the purchase.** It covers the buyer's phones on that store, in whichever Ring each one is. A phone on the other store needs its own Subscription. The stores name no account to us, only a purchase, so a silent fuse of 10 phones per purchase bounds a copied receipt. The fuse is not a plan limit and is not shown anywhere.
- **Hosted time belongs to the Ring.** Each paid period is credited once and stays where it was credited: to the Ring of the first phone of the purchase that asks once the period exists. Nothing moves afterwards: a phone that changes Ring takes the next period with it, and time on a deleted Ring is lost. The operator repairs single cases by hand with a Grant.
- **A phone proves itself.** Every registration is signed with the phone's own key and carries the Ring's Roster. A Ring id is derived from its founder's key and the Roster is a signed chain, so the gateway verifies membership itself and trusts no Relay. It keeps the newest Roster it has seen for each Ring and refuses older ones; a removed phone therefore lasts until a current one next registers.
- **Grants.** A phone grant names one phone by its support ID (its public key). A Ring grant names a Ring and covers every phone that proves membership; it is for Rings the operator knows. Both have a tier and an end date. A Hosted phone grant credits the Ring it is first used in until it ends.
- **What counts as paid.** The free trial and store promo or offer codes count. Play test purchases and App Store sandbox (TestFlight) purchases do not; testers get a Grant. Family Sharing is off on the products.

At registration the gateway returns two things: a push blob sealed to itself (device token, platform, Ring, tier, expiry), which the Relay presents to request a push, and an entitlement token it signs (Ring, tier, expiry, at most 7 days), which is only the Hosted Relay's routing pass. It never registers a phone for push.

## Considered Options

- **Free push funded by the maintainer.** Rejected: the cost grows with adoption and is paid personally.
- **Background polling of the user's own Relay.** Rejected: iOS gives apps no reliable background execution, and an Android foreground service costs battery and a permanent notification.
- **One purchase per Ring, shared by token.** Rejected: whoever holds the token could pass it on, and one purchase would serve unrelated Rings.
- **A cap on phones as a plan rule.** Rejected: "the account's devices" should not need a visible number.
- **A Hosted purchase that unlocks every Ring its phones are in.** Rejected: with the fuse, one fee could unlock ten Rings.
- **A Hosted purchase bound to one Ring and movable after a while.** Rejected: crediting each period once needs no cooldown and cannot be rotated.
- **A grant claimed by the first phone that asks.** Rejected: a Ring id is no secret.

## Consequences

- The gateway keeps state per Ring (the newest Roster, daily counters) and per purchase (its phones, its credited periods), and runs the Roster chain rules that the Relay already runs.
- A token already on a Relay lasts until its own expiry after a refund or a removed Grant.
- The gateway core uses only web-standard APIs and ships with Workers and Deno adapters.
