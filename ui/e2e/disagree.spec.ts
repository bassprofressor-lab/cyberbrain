import { expect, test } from "@playwright/test";
import { serve, type Serving } from "./serve";

/** Two notes of one ring that say opposite things: the search page quotes both, older first. */
let running: Serving;

test.beforeAll(async () => {
  running = await serve([
    { ring: 2, kind: "decision", name: "freigabe-alt", body: "Zahlungen ab 500 Euro brauchen die Freigabe von Frau Berger." },
    { ring: 2, kind: "decision", name: "freigabe-neu", body: "Zahlungen brauchen keine Freigabe mehr, auch nicht ab 500 Euro." },
  ]);
});
test.afterAll(() => running?.stop());

test("the search page warns of two notes of one ring that contradict each other", async ({ page }) => {
  await page.goto(running.url);
  await page.getByRole("button", { name: /full view/i }).click();
  await page.getByRole("link", { name: /^Search/ }).click();
  await page.getByRole("main").getByRole("textbox").first().fill("Zahlungen Freigabe 500 Euro");
  const warning = page.getByRole("note").filter({ hasText: "may contradict each other" });
  await expect(warning).toHaveCount(1);
  await expect(warning.getByRole("listitem")).toHaveText([/older.*brauchen die Freigabe/, /newer.*keine Freigabe mehr/]);
  if (process.env.E2E_SHOT) await page.screenshot({ path: process.env.E2E_SHOT });
});
