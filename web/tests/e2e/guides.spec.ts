import { expect, test } from "@playwright/test";

test.beforeEach(async ({ page }) => {
  await page.route("https://umami.xingkaixin.me/**", (route) => route.abort());
});

test("all articles and their internal links are reachable", async ({
  page,
  request,
}) => {
  for (const prefix of ["", "/zh", "/ja"]) {
    await page.goto(`${prefix}/guides/`);
    const paths = await page
      .locator(".guide-card > a")
      .evaluateAll((links) => links.map((link) => link.getAttribute("href")!));
    expect(paths.length).toBeGreaterThan(0);
    for (const path of paths) {
      const response = await page.goto(path);
      expect(response?.ok(), path).toBe(true);
      const links = await page
        .locator('main a[href^="/"]')
        .evaluateAll((elements) =>
          elements.map((el) => el.getAttribute("href")!),
        );
      for (const href of new Set(links)) {
        const res = await request.get(href);
        expect(res.ok(), href).toBe(true);
        const hashIdx = href.indexOf("#");
        if (hashIdx >= 0) {
          const hash = decodeURIComponent(href.slice(hashIdx + 1));
          const html = await res.text();
          expect(html, `missing anchor #${hash} in ${href}`).toContain(
            `id="${hash}"`,
          );
        }
      }
    }
  }
});

test("guide quick-install card defaults to npx, copies commands, and FAQ emits JSON-LD", async ({
  context,
  page,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.goto("/guides/export-cursor-chat-history/");

  const heroInstall = page.locator("[data-guide-hero-install]");
  await expect(heroInstall).toBeVisible();
  await heroInstall.locator("[data-ginst-copy]").click();
  await expect
    .poll(() => page.evaluate(() => navigator.clipboard.readText()))
    .toBe("npx @agent-dump/cli list --days 30 -q 'provider:cursor'");
  await heroInstall.getByRole("button", { name: "Homebrew", exact: true }).click();
  await heroInstall.locator("[data-ginst-copy]").click();
  await expect
    .poll(() => page.evaluate(() => navigator.clipboard.readText()))
    .toBe("brew install xingkaixin/tap/agent-dump");

  const installBox = page.locator("[data-guide-install]");
  await expect(installBox).toBeVisible();
  await expect(
    installBox.getByRole("button", { name: "npx", exact: true }),
  ).toHaveAttribute("aria-pressed", "true");
  await installBox.locator("[data-ginst-copy]").click();
  await expect
    .poll(() => page.evaluate(() => navigator.clipboard.readText()))
    .toBe("npx @agent-dump/cli list --days 30");
  await installBox.getByRole("button", { name: "Homebrew", exact: true }).click();
  await installBox.locator("[data-ginst-copy]").click();
  await expect
    .poll(() => page.evaluate(() => navigator.clipboard.readText()))
    .toBe("brew install xingkaixin/tap/agent-dump");
  await expect(
    installBox.locator('a[href="https://codesesh.xingkaixin.me/"]'),
  ).toBeVisible();

  const jsonLdText = await page
    .locator('script[type="application/ld+json"]')
    .textContent();
  const jsonLd = JSON.parse(jsonLdText ?? "{}");
  const faq = jsonLd["@graph"]?.find(
    (node: { "@type"?: string }) => node["@type"] === "FAQPage",
  );
  expect(faq?.mainEntity?.length).toBeGreaterThan(0);
  const article = jsonLd["@graph"]?.find(
    (node: { "@type"?: string }) => node["@type"] === "Article",
  );
  expect(article?.datePublished).toBeTruthy();
  expect(article?.image).toContain("/assets/og-image.png");
});

test("Claude Code and Codex guides expose comparison table, anchors, and copy tracking", async ({
  context,
  page,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.addInitScript(() => {
    const events: { name: string; data: Record<string, string> }[] = [];
    (window as unknown as { __umamiEvents: typeof events }).__umamiEvents =
      events;
    (
      window as unknown as {
        umami: { track: (name: string, data: Record<string, string>) => Promise<void> };
      }
    ).umami = {
      track: async (name: string, data: Record<string, string>) => {
        events.push({ name, data });
      },
    };
  });

  await page.goto("/guides/export-claude-code-conversations/");
  await expect(page.locator(".prose table")).toContainText("total_cost_usd");
  await page.locator(".guide-copy").first().click();
  await expect
    .poll(() =>
      page.evaluate(
        () =>
          (
            window as unknown as {
              __umamiEvents: { name: string; data: Record<string, string> }[];
            }
          ).__umamiEvents,
      ),
    )
    .toContainEqual({
      name: "guide-copy",
      data: {
        locale: "en",
        guide: "export-claude-code-conversations",
        target: "intro",
      },
    });

  await page.goto("/guides/export-codex-session/");
  await expect(page.locator('[id="2-find-the-session-uri"]')).toBeVisible();
  await expect(page.locator('[id="3-export-to-markdown"]')).toBeVisible();
});

test("guide tables are wrapped in a keyboard-focusable scrollable region", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1280, height: 800 });

  for (const { path, label } of [
    { path: "/guides/export-claude-code-conversations/", label: "Data table" },
    { path: "/zh/guides/export-claude-code-conversations/", label: "数据表格" },
  ]) {
    const response = await page.goto(path);
    expect(response?.ok(), path).toBe(true);

    const wrap = page.locator(".prose-table-wrap");
    await expect(wrap).toHaveCount(1);
    await expect(wrap).toHaveAttribute("tabindex", "0");
    await expect(wrap).toHaveAttribute("role", "region");
    await expect(wrap).toHaveAttribute("aria-label", label);

    const tableDisplay = await wrap
      .locator("table")
      .evaluate((el) => getComputedStyle(el).display);
    expect(tableDisplay).toBe("table");

    await wrap.scrollIntoViewIfNeeded();
    await wrap.focus();
    await expect(wrap).toBeFocused();

    const overflows = await wrap.evaluate(
      (el) => el.scrollWidth > el.clientWidth,
    );
    expect(overflows, `expected table to overflow horizontally on ${path}`).toBe(
      true,
    );

    await page.keyboard.press("ArrowRight");
    await expect
      .poll(() => wrap.evaluate((el) => el.scrollLeft))
      .toBeGreaterThan(0);
  }
});
