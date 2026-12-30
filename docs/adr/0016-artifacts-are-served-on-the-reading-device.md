# Artifacts stay on the Host and are served on the device that reads them

An agent can make an Artifact: an HTML page that the user looks at and can answer. The page runs scripts that an agent wrote, perhaps from text it read somewhere. It must open on every device of the user, and nobody else may get it.

The Host keeps the Artifact with the agent's session. When the user opens it, the desktop or the phone gets the whole page over the connection it already has, end to end encrypted, and serves it from a small HTTP server on `127.0.0.1` in its own process (`crates/artifact-view`). The desktop opens that address in the user's browser. The phone opens it in a WebView.

- **Not on the web.** We did not put Artifacts on a server of ours. There is nothing to share, to leak or to pay for, and the Relay sees only encrypted frames.
- **A link that looks like any other.** The link that an agent prints is `https://ottiri.com/artifact/<id>`. It was `ottiri://artifact/<id>` in 0.3.6, which still works, but small models turned that into other addresses. Ottiri recognizes the link and asks the Host. Outside Ottiri, the website says where the Artifact is; it then learns the id and nothing else. The user does not depend on the link: the Host announces a new Artifact to every device by itself.
- **The browser and not a view in the window.** The desktop is built with Slint, which has no web view. An embedded browser would add a large part to every download that we would have to keep safe. The user's browser is already there and up to date.
- **No copies.** A device keeps what it fetched in memory while Ottiri runs. When the Host is offline, a page that was not open yet cannot open.
- **Two layers.** Ottiri's bar is the page of that address. The agent's page is in an iframe with `sandbox="allow-scripts"` and the same `sandbox` in its Content-Security-Policy, so it has an origin of its own: no cookies, no storage, no way to the bar, to other Artifacts or to other local servers. The two have different secrets in their paths. The address given to the browser works once.
- **Only the user sends.** The page can propose a text with `ottiri.send(text)`. The bar shows the whole of it and never exchanges it while it is open. The user can change it, send it or drop it. The text arrives as the user's message, with the Artifact and its version in front. A page with several questions gives each answer with `ottiri.answer(question, answer, total)`. The bar only collects and counts them; they become a text when the user asks to review it, and then the same rules apply. Answers to one version never mix with those to another.

## Consequences

The page may load scripts, styles, fonts and pictures from any `https` address, because pages without libraries would be poor. `fetch`, WebSockets and forms are blocked. That keeps a page simple, but it is not a wall against leaks: a page can put what it shows into the address of a picture. An agent that wants to leak something can do that without an Artifact too, so this adds no new power. A page can also ask for a picture from an `https` server in the user's own network. It learns only whether one answers, and a policy cannot exclude those addresses. Both are reasons why the page gets nothing from Ottiri except its own files.

While an Artifact is open, a program of the same user on the same device could find the address in the browser's own data. Such a program can already read everything else the user can.

A change of the page gives a new version under the same link. Only the newest one is kept. An open page says that there is a new version and does not change under the user's eyes. Artifacts that nobody opened or changed for 30 days are deleted. A Host keeps at most 2 GB of them.
