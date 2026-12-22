// The hub's pages in a real browser: set the password, sign out, sign in, and see that no
// page is wider than a phone.
//
// The Rust tests write the headers a browser is expected to send. They cannot notice a page
// whose own headers make the browser send something else, which is how the sign-in was broken
// from 0.12.0 to 0.13.3 with every test green.
//
//   cyberbrain hub serve --data <empty dir> --addr 127.0.0.1:17788
//   node scripts/hub-browser-check.mjs http://127.0.0.1:17788 [screenshot dir]
//
// Only against a hub made for this: it sets a password. PLAYWRIGHT names the module to load
// when it is not installed beside this file.
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const { chromium } = require(process.env.PLAYWRIGHT ?? "@playwright/test");
const [base, shots] = process.argv.slice(2);
if (!base) {
  console.error("usage: node scripts/hub-browser-check.mjs <hub url> [screenshot dir]");
  process.exit(2);
}
const password = "Wegwerf-Pruefung-1234";
let failed = 0;
const check = (ok, what) => {
  console.log(`${ok ? "ok    " : "FAILED"} ${what}`);
  if (!ok) failed = 1;
};

const browser = await chromium.launch({});
const page = await (await browser.newContext()).newPage();
const posts = [];
page.on("response", async (r) => {
  if (r.request().method() !== "POST") return;
  const origin = (await r.request().allHeaders()).origin;
  posts.push(`${new URL(r.url()).pathname} origin=${origin} -> ${r.status()}`);
});
const submit = async () => {
  await Promise.all([page.waitForNavigation(), page.click("button[type=submit]")]);
  return posts.at(-1) ?? "no form was posted";
};

console.log("Chromium", browser.version());
await page.goto(base);
const fields = page.locator("input[type=password]");
for (let i = 0; i < (await fields.count()); i++) await fields.nth(i).fill(password);
let answer = await submit();
check(answer.endsWith("-> 303"), `set the password: ${answer}`);

await page.context().clearCookies();
await page.goto(base);
await page.fill("input[type=password]", password);
answer = await submit();
check(answer.endsWith("-> 303"), `sign in: ${answer}`);
check((await page.locator("input[type=password][name=password]").count()) === 0, "signed in");

await page.setViewportSize({ width: 390, height: 844 });
const over = await page.evaluate(() => document.documentElement.scrollWidth - innerWidth);
check(over <= 0, `phone, 390 px wide: ${over} px too wide`);
if (shots) await page.screenshot({ path: `${shots}/hub-phone.png`, fullPage: true });
await browser.close();
process.exit(failed);
