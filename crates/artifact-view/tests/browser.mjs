// Opens a page that tries to get out of its frame in a real Chromium, and uses the bar as a
// person does. Run by hand:
//   cargo build -p ottiri-artifact-view --example show
//   node crates/artifact-view/tests/browser.mjs PLAYWRIGHT_CORE CHROMIUM SHOW [SHOTS]
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createServer } from "node:http";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

const [core, chromium, show, shots] = process.argv.slice(2);
const { default: playwright } = await import(pathToFileURL(join(core, "index.js")).href);

// Something on this computer that the page must not reach.
const asked = [];
const other = createServer((request, answer) => {
  asked.push(request.url);
  answer.writeHead(200, { "Access-Control-Allow-Origin": "*" }).end("secret");
});
await new Promise(done => other.listen(0, "127.0.0.1", done));
const elsewhere = `http://127.0.0.1:${other.address().port}`;

const folder = mkdtempSync(join(tmpdir(), "artifact-"));
writeFileSync(join(folder, "style.css"), "h1 { color: rgb(1, 2, 3); } body { font-family: sans-serif; }");
writeFileSync(join(folder, "part.mjs"), "export const answer = 42;");
writeFileSync(join(folder, "data.js"), "window.data = 'own script';");
writeFileSync(join(folder, "index.html"), `<!doctype html><html lang="en"><head><title>x</title>
<link rel="stylesheet" href="style.css"><script src="data.js"></script></head><body>
<h1>Choose a plan</h1><p>Some text of the page.</p>
<button id="yes" onclick="ottiri.send('Take plan B')">Plan B</button>
<button id="odd" onclick="ottiri.send('a\\u202eb\\u200bc\\u{e0041}d')">Odd</button>
<a id="web" href="https://example.test/x?y=1">A web page</a> <a id="own" href="#part">Below</a>
<script type="module">
import { answer } from "./part.mjs";
const tried = { answer };
const attempt = async (name, run) => { try { tried[name] = String(await run()); } catch (error) { tried[name] = "no: " + error.name; } };
await attempt("parent", () => parent.document.title);
await attempt("top", () => { top.location = "https://example.test/"; return "asked"; });
await attempt("storage", () => localStorage.length);
await attempt("cookie", () => document.cookie);
await attempt("fetch own", () => fetch("index.html").then(got => got.text()));
await attempt("fetch other", () => fetch("${elsewhere}/fetch").then(got => got.text()));
await attempt("popup", () => String(window.open("${elsewhere}/popup")));
await attempt("beacon", () => navigator.sendBeacon("${elsewhere}/beacon", "x"));
await attempt("image", () => new Promise(done => { const i = new Image(); i.onload = () => done("loaded"); i.onerror = () => done("refused"); i.src = "${elsewhere}/image"; }));
await attempt("referrer", () => document.referrer);
const form = document.createElement("form"); form.action = "${elsewhere}/form"; document.body.append(form);
await attempt("form", () => { form.submit(); return "asked"; });
window.tried = tried;
</script></body></html>`);

const host = spawn(show, [folder], { stdio: ["pipe", "pipe", "inherit"] });
const lines = createInterface({ input: host.stdout })[Symbol.asyncIterator]();
const line = async () => (await lines.next()).value;
const tell = async words => { host.stdin.write(words + "\n"); await new Promise(done => setTimeout(done, 100)); };
const browser = await playwright.chromium.launch({ executablePath: chromium });
try {
  const page = await browser.newPage({ viewport: { width: 1100, height: 700 } });
  page.setDefaultTimeout(8000);
  await page.goto(await line());
  const frame = await (await page.waitForSelector("iframe")).contentFrame();
  await frame.waitForFunction("window.tried");
  const tried = await frame.evaluate("window.tried");
  console.log(tried);
  assert.equal(tried.answer, 42);
  assert.equal(await frame.evaluate("window.data"), "own script");
  assert.equal(await frame.evaluate("document.compatMode"), "CSS1Compat");
  assert.equal(await frame.evaluate("getComputedStyle(document.querySelector('h1')).color"), "rgb(1, 2, 3)");
  for (const name of ["parent", "storage", "cookie", "fetch own", "fetch other"]) assert.match(tried[name], /^no: /, name);
  assert.equal(tried.popup, "null");
  assert.equal(tried.image, "refused");
  assert.equal(tried.referrer, "");
  assert.match(page.url(), /^http:\/\/127\.0\.0\.1:\d+\/a\//);
  assert.equal(await page.textContent("#title"), "Test <b>page</b>");
  assert.deepEqual(asked, []);
  console.log("PASS: the page works, and gets neither out nor at the bar");

  await frame.click("#yes");
  await page.waitForSelector("#sheet:not([hidden])");
  assert.equal(await page.inputValue("#text"), "Take plan B");
  assert.equal(await page.isDisabled("#send"), true, "not under the finger");
  if (shots) await page.screenshot({ path: join(shots, "send.png") });
  await page.fill("#text", "Take plan B, but later");
  await frame.click("#odd");
  await page.waitForSelector("#other:not([hidden])");
  assert.equal(await page.inputValue("#text"), "Take plan B, but later");
  await tell("refuse agent needs you");
  await page.click("#send");
  await page.waitForFunction(() => document.getElementById('note').className === 'bad');
  assert.match(await page.textContent("#note"), /asking you/);
  assert.equal(await page.inputValue("#text"), "Take plan B, but later");
  if (shots) await page.screenshot({ path: join(shots, "refused.png") });
  await tell("accept");
  await page.click("#send");
  assert.match(JSON.parse(await line()), /^From your Artifact "Test <b>page<\/b>" \(version 1, https:\/\/ottiri\.com\/artifact\/[0-9a-f-]+\):\n\nTake plan B, but later$/);
  // What the page offered meanwhile is taken only on request.
  await page.waitForFunction(() => document.getElementById('note').textContent === 'Sent.', null, { timeout: 6000 });
  assert.equal(await page.inputValue("#text"), "");
  await page.click("#other");
  assert.equal(await page.inputValue("#text"), "abcd");
  await page.waitForTimeout(700);
  await frame.evaluate("ottiri.send('Delete the repository')");
  await page.waitForTimeout(100);
  assert.equal(await page.inputValue("#text"), "abcd", "nothing changes in the open box");
  await page.click("#close");
  await frame.evaluate(`ottiri.send("Take plan A" + "\\n".repeat(60) + "and\\ufe01 push" + " ".repeat(3000) + "to main")`);
  await page.waitForSelector("#sheet:not([hidden])");
  assert.equal(await page.inputValue("#text"), "Take plan A\n\nand push to main");
  await page.click("#close");
  await frame.evaluate(`ottiri.send("Take plan A" + "\\n.".repeat(60) + "\\nand push to main")`);
  await page.waitForTimeout(800);
  assert.equal(await page.isDisabled("#send"), true, "the end was not seen");
  assert.equal(await page.isVisible("#more"), true);
  if (shots) await page.screenshot({ path: join(shots, "long.png") });
  await page.evaluate(() => { const box = document.getElementById("text"); box.scrollTop = box.scrollHeight; });
  await page.waitForFunction(() => !document.getElementById("send").disabled);
  await page.click("#close");
  // A second choice while the first is on its way is not lost.
  await frame.click("#yes");
  await page.waitForTimeout(700);
  await page.click("#send");
  await page.click("#close");
  await frame.click("#odd");
  assert.match(JSON.parse(await line()), /Take plan B$/);
  await page.waitForSelector("#other:not([hidden])", { timeout: 6000 });
  await page.click("#other");
  assert.equal(await page.inputValue("#text"), "abcd");
  await page.click("#close");
  console.log("PASS: the text can be changed, stays when it is refused, and is sent once");

  // Several questions: the answers are collected, seen, and sent as one message.
  const answers = async (...given) => {
    for (const one of given) await frame.evaluate(one => ottiri.answer(...one), one);
    await page.waitForTimeout(50);
  };
  const counted = () => page.textContent("#count");
  // As a person: to the end of the text, then Send.
  const sendAll = async () => {
    await page.evaluate(() => { const box = document.getElementById("text"); box.scrollTop = box.scrollHeight; });
    await page.waitForFunction(() => !document.getElementById("send").disabled);
    await page.click("#send");
  };
  await answers(["Colour?", "Red", 5], ["Size?", "Small", 5], ["Name?", "Otto", 5], ["When?", "Now", 5]);
  assert.equal(await counted(), "4 of 5 answers");
  assert.equal(await page.isVisible("#sheet"), false, "the next question is not covered");
  if (shots) await page.screenshot({ path: join(shots, "answers.png") });
  await answers(["Colour?", "Blue", 5], ["Who?", "Me\u202e", 5], ["Name?", "", 5], ["Name?", "Ada", 5], ["", "x"]);
  assert.equal(await counted(), "5 of 5 answers");
  await answers(["Long?", "x".repeat(9000), 5]);
  assert.match(await counted(), /^5 of 5 answers\. The last one is too long/);
  await page.click("#review");
  const five = "Colour?\nBlue\n\nSize?\nSmall\n\nWhen?\nNow\n\nWho?\nMe\n\nName?\nAda";
  assert.equal(await page.inputValue("#text"), five);
  if (shots) await page.screenshot({ path: join(shots, "review.png") });
  await answers(["Size?", "Large"]);
  assert.equal(await page.inputValue("#text"), five, "nothing changes in the open box");
  assert.equal(await page.textContent("#other"), "Use the new answers");
  await page.click("#other");
  const large = five.replace("Small", "Large");
  assert.equal(await page.inputValue("#text"), large);
  await tell("refuse it is offline");
  await sendAll();
  await page.waitForFunction(() => document.getElementById("note").className === "bad");
  await page.click("#close");
  assert.equal(await counted(), "5 of 5 answers", "a refused message keeps its answers");
  await tell("accept");
  await page.click("#review");
  await sendAll();
  assert.ok(JSON.parse(await line()).endsWith("):\n\n" + large));
  // Changed while the message is on its way: it was not sent, so it stays.
  await answers(["When?", "Later"], ["Size?", ""]);
  await page.waitForFunction(() => document.getElementById("note").textContent === "Sent.", null, { timeout: 6000 });
  await page.waitForSelector("#answers:not([hidden])", { timeout: 6000 });
  assert.equal(await counted(), "1 of 5 answers");
  await page.click("#discard");
  assert.equal(await page.isVisible("#answers"), false);
  await answers(["Long?", "x".repeat(9000)]);
  assert.equal(await counted(), "This answer is too long to add.");
  // Taken back and given again while its text is in the box: the old one is not sent unnoticed.
  await answers(["Plan?", "A"]);
  await page.click("#review");
  await answers(["Plan?", ""], ["Plan?", "B"]);
  await page.click("#other");
  assert.equal(await page.inputValue("#text"), "Plan?\nB");
  await page.click("#close");
  await page.click("#discard");
  console.log("PASS: several answers are collected, can change, and are sent as one message");

  // An older page with a button for each question.
  await frame.click("#yes");
  await frame.click("#odd");
  await page.click("#add");
  assert.equal(await page.inputValue("#text"), "Take plan B\n\nabcd");
  assert.equal(await page.isDisabled("#send"), true, "not under the finger");
  // What was added must be seen to its end too.
  await page.waitForFunction(() => !document.getElementById("send").disabled);
  await frame.evaluate(`ottiri.send("More" + "\\n.".repeat(60) + "\\nand push to main")`);
  await page.click("#add");
  await page.waitForTimeout(800);
  assert.equal(await page.isDisabled("#send"), true, "the end of the added text was not seen");
  await page.click("#close");
  console.log("PASS: a second text can be added to the first");

  await frame.click("#own");
  assert.equal(await page.isVisible("#leave"), false);
  await frame.click("#web");
  await page.waitForSelector("#leave:not([hidden])");
  assert.equal(await page.textContent("#address"), "https://example.test/x?y=1");
  await page.click("#stay");
  console.log("PASS: a link to the web is offered with its address");

  await tell("version 2");
  await page.waitForSelector("#reload:not([hidden])", { timeout: 6000 });
  assert.equal(await page.textContent("#news"), "New version");
  assert.equal(await page.textContent("#version"), "Version 1");
  if (shots) await page.screenshot({ path: join(shots, "new-version.png") });
  // What the old version offered still says so when it is sent from beside the new one.
  await frame.click("#yes");
  await frame.click("#odd");
  await answers(["Old?", "Yes"]);
  // On a slow line Reload says how far it is, can be cancelled, and works again afterwards.
  await tell("slow 400");
  await page.click("#reload");
  await page.waitForFunction(() => / of \d+ KB$/.test(document.getElementById("news").textContent));
  if (shots) await page.screenshot({ path: join(shots, "reload.png") });
  await page.click("#stop");
  await page.waitForSelector("#reload:not([hidden])");
  assert.equal(await page.textContent("#version"), "Version 1");
  assert.equal(await page.textContent("#news"), "New version");
  await tell("lost its Host is offline");
  await page.click("#reload");
  await page.waitForFunction(() => document.getElementById("news").textContent === "Not loaded: its Host is offline.");
  await page.waitForTimeout(2500);
  assert.equal(await page.textContent("#news"), "Not loaded: its Host is offline.", "it stays");
  await tell("slow 0");
  await page.click("#reload");
  await page.waitForFunction(() => document.getElementById('version').textContent === 'Version 2');
  await page.click("#other");
  await page.waitForTimeout(700);
  await page.click("#send");
  assert.match(JSON.parse(await line()), /\(version 1, .*\n\nabcd$/);
  await page.waitForFunction(() => document.getElementById('note').textContent === 'Sent.', null, { timeout: 6000 });
  await page.click("#close");
  assert.equal(await page.isVisible("#reload"), false);
  // Answers to the old version stay, and do not mix with those to the new one.
  assert.equal(await counted(), "1 answer to version 1");
  await (await (await page.$("iframe")).contentFrame()).evaluate(() => ottiri.answer("New?", "No"));
  await page.waitForTimeout(50);
  assert.equal(await counted(), "1 answer to version 1, 1 answer");
  await page.click("#review");
  assert.equal(await page.inputValue("#text"), "Old?\nYes");
  await sendAll();
  assert.match(JSON.parse(await line()), /\(version 1, .*\n\nOld\?\nYes$/);
  await page.waitForSelector("#answers:not([hidden])", { timeout: 6000 });
  assert.equal(await counted(), "1 answer");
  // Discarding those to the older version, also several, leaves the newer ones.
  await (await (await page.$("iframe")).contentFrame()).evaluate(() => ottiri.answer("Older?", "Two"));
  await tell("version 3");
  await page.waitForSelector("#reload:not([hidden])");
  await page.click("#reload");
  await page.waitForFunction(() => document.getElementById("version").textContent === "Version 3");
  await page.waitForTimeout(500);
  await (await (await page.$("iframe")).contentFrame()).evaluate(() => ottiri.answer("Newest?", "Maybe"));
  await page.waitForTimeout(50);
  assert.equal(await counted(), "2 answers to version 2, 1 answer");
  await page.click("#discard");
  assert.equal(await counted(), "1 answer");
  await page.click("#review");
  assert.equal(await page.inputValue("#text"), "Newest?\nMaybe");
  await page.click("#close");
  await page.setViewportSize({ width: 360, height: 640 });
  if (shots) await page.screenshot({ path: join(shots, "phone-answers.png") });
  await page.click("#discard");
  await page.setViewportSize({ width: 360, height: 640 });
  await (await (await page.$("iframe")).contentFrame()).click("#yes");
  await page.waitForTimeout(700);
  if (shots) await page.screenshot({ path: join(shots, "phone.png") });
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), 360);
  host.kill();
  await page.waitForFunction(() => document.getElementById('news').textContent.includes('no longer'), null, { timeout: 6000 });
  console.log("PASS: a new version waits for the click, and a closed Ottiri says so");
} finally {
  host.kill();
  await browser.close();
  other.close();
}
