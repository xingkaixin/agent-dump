import { expect, test } from "@playwright/test";

const locales = [
  {
    name: "English",
    path: "/",
    htmlLang: "en",
    heroH1: "Local AI sessions, ready for your next Agent.",
    agentModeLabel: "For AI Agents",
    excerptTabLabel: "Excerpt",
    blogLabel: "Blog",
    blogHref: "https://xingkaixin.me/en/",
  },
  {
    name: "Chinese",
    path: "/zh/",
    htmlLang: "zh-Hans",
    heroH1: "让本地 AI 对话，随时接力给下一个 Agent。",
    agentModeLabel: "给 AI Agent 装能力",
    excerptTabLabel: "摘录",
    blogLabel: "博客",
    blogHref: "https://xingkaixin.me/",
  },
  {
    name: "Japanese",
    path: "/ja/",
    htmlLang: "ja",
    heroH1: "ローカルの AI 対話を、次の Agent の文脈へ。",
    agentModeLabel: "AI Agent 向け",
    excerptTabLabel: "抜粋",
    blogLabel: "ブログ",
    blogHref: "https://xingkaixin.me/en/",
  },
] as const;

test.beforeEach(async ({ page }) => {
  await page.route("https://umami.xingkaixin.me/**", (route) => route.abort());
});

for (const locale of locales) {
  test(`${locale.name} landing page copies the real install commands`, async ({
    context,
    page,
  }) => {
    await context.grantPermissions(["clipboard-read", "clipboard-write"]);
    const response = await page.goto(locale.path);
    expect(response?.ok()).toBe(true);
    await expect(page.locator("html")).toHaveAttribute("lang", locale.htmlLang);
    await expect(page.locator("#hero h1")).toHaveText(locale.heroH1);

    const heroQuick = page.locator("[data-hero-quick]");
    await expect(heroQuick.locator("[data-hero-cmd-text]")).toHaveText(
      "npx @agent-dump/cli browse --days 7",
    );
    await heroQuick.locator("[data-quick-copy]").click();
    await expect
      .poll(() => page.evaluate(() => navigator.clipboard.readText()))
      .toBe("npx @agent-dump/cli browse --days 7");

    const agentTab = heroQuick.getByRole("tab", {
      name: locale.agentModeLabel,
      exact: true,
    });
    await agentTab.click();
    await expect(agentTab).toHaveAttribute("aria-selected", "true");
    await expect(heroQuick.locator("[data-hero-cmd-text]")).toHaveText(
      "npx skills add xingkaixin/agent-dump",
    );
    await heroQuick.locator("[data-quick-copy]").click();
    await expect
      .poll(() => page.evaluate(() => navigator.clipboard.readText()))
      .toBe("npx skills add xingkaixin/agent-dump");

    await expect(
      page.locator('#hero a[href="https://codesesh.xingkaixin.me/"]'),
    ).toBeVisible();
    await expect(
      page.locator('.bnd a[href="https://codesesh.xingkaixin.me/"]'),
    ).toBeVisible();

    const wb = page.locator("[data-hero-workbench]");
    await wb.locator('[data-hit-uri="claude://7f3c91"]').click();
    await expect(wb.locator("[data-wb-uri]")).toHaveText("claude://7f3c91");
    await expect(wb.locator("[data-wb-source]")).toContainText(
      "source: claude://7f3c91#msg-14",
    );

    await wb.getByRole("tab", { name: "JSON", exact: true }).click();
    const jsonPane = wb.locator('[data-wb-pane="json"]');
    await expect(jsonPane).toBeVisible();
    const parsedJson = JSON.parse(
      (await jsonPane.locator("[data-wb-json-code]").textContent()) ?? "",
    );
    expect(parsedJson).toMatchObject({
      schema_version: 1,
      kind: "read",
      status: "ok",
      has_more: false,
      data: {
        uri: "claude://7f3c91",
        total_messages: 26,
        next_cursor: null,
      },
    });
    expect(parsedJson.data.revision).toMatch(/^[0-9a-f]{64}$/);
    expect(parsedJson.data.options).toMatchObject({
      order: "asc",
      role: "user",
      keyword: "auth timeout",
    });
    expect(parsedJson.data.messages[0]).toMatchObject({
      position: 14,
      locator: `${parsedJson.data.revision}:14`,
      role: "user",
      truncated: false,
    });

    await wb.getByRole("tab", { name: locale.excerptTabLabel, exact: true }).click();
    const excerptPane = wb.locator('[data-wb-pane="excerpt"]');
    await expect(excerptPane).toBeVisible();
    await expect(excerptPane).toContainText("source: claude://7f3c91#msg-14");
    await expect(excerptPane).toContainText(
      `--message ${parsedJson.data.revision}:14 --before 0 --after 1 --format markdown --output ./excerpts`,
    );
    await expect(excerptPane).toContainText(
      "./excerpts/claudecode/7f3c91.messages-14-15.md",
    );

    const install = page.locator("#install");
    for (const [label, command] of [
      ["npm", "npm install -g @agent-dump/cli"],
      [
        "curl",
        "curl -sSfL https://github.com/xingkaixin/agent-dump/releases/latest/download/install.sh | sh",
      ],
      ["Homebrew", "brew install xingkaixin/tap/agent-dump"],
      [
        "Scoop",
        "scoop bucket add xingkaixin https://github.com/xingkaixin/scoop-bucket\nscoop install xingkaixin/agent-dump",
      ],
    ]) {
      const tab = install.getByRole("button", { name: label, exact: true });
      await tab.scrollIntoViewIfNeeded();
      await expect(async () => {
        await tab.click();
        await expect(tab).toHaveAttribute("aria-pressed", "true");
      }).toPass();
      const panel = install.getByRole("region", { name: label, exact: true });
      await panel.getByRole("button").click();
      await expect
        .poll(() => page.evaluate(() => navigator.clipboard.readText()))
        .toBe(command);
    }

    const blogLinks = page.locator('footer a[href^="https://xingkaixin.me/"]');
    await expect(blogLinks).toHaveCount(1);
    await expect(blogLinks).toHaveText(locale.blogLabel);
    await expect(blogLinks).toHaveAttribute("href", locale.blogHref);
    await expect(blogLinks).toHaveAttribute("target", "_blank");
    await expect(blogLinks).toHaveAttribute("rel", "noopener");

    const jsonLdText = await page
      .locator('script[type="application/ld+json"]')
      .textContent();
    const jsonLd = JSON.parse(jsonLdText ?? "{}");
    const author = jsonLd["@graph"]?.find(
      (node: { "@type"?: string }) => node["@type"] === "Person",
    );
    expect(author).toMatchObject({
      "@type": "Person",
      name: "XingKaiXin",
      url: "https://xingkaixin.me/",
    });
  });

  test(`${locale.name} landing page command boxes are keyboard focusable and scrollable`, async ({
    page,
  }) => {
    await page.setViewportSize({ width: 1280, height: 800 });
    const response = await page.goto(locale.path);
    expect(response?.ok()).toBe(true);

    const boxes = page.locator("#agents .cbox");
    await expect(boxes).toHaveCount(3);

    let scrolledCount = 0;
    for (let index = 0; index < 3; index++) {
      const box = boxes.nth(index);
      const headingId = `dev-step-${index + 1}`;
      await expect(box).toHaveAttribute("tabindex", "0");
      await expect(box).toHaveAttribute("role", "region");
      await expect(box).toHaveAttribute("aria-labelledby", headingId);
      const heading = page.locator(`#${headingId}`);
      await expect(heading).toBeVisible();
      const headingText = ((await heading.textContent()) ?? "").trim();
      expect(headingText.length).toBeGreaterThan(0);

      await box.scrollIntoViewIfNeeded();
      await box.focus();
      await expect(box).toBeFocused();

      const overflows = await box.evaluate(
        (el) => el.scrollWidth > el.clientWidth,
      );
      if (overflows) {
        await page.keyboard.press("ArrowRight");
        await expect
          .poll(() => box.evaluate((el) => el.scrollLeft))
          .toBeGreaterThan(0);
        scrolledCount++;
      }
    }
    expect(scrolledCount).toBeGreaterThan(0);
  });
}

test("browser language suggests translations only when they exist", async ({
  browser,
}) => {
  const context = await browser.newContext({ locale: "ja-JP" });
  const page = await context.newPage();
  await page.goto("/guides/export-codex-session/");
  await expect(page).toHaveURL("/guides/export-codex-session/");
  const banner = page.locator("[data-locale-banner]");
  await expect(banner).toBeVisible();
  await expect(banner.locator("[data-locale-link]")).toHaveAttribute(
    "href",
    "/ja/guides/export-codex-session/",
  );

  await page.goto("/guides/save-ai-conversations-to-obsidian/");
  await expect(page).toHaveURL("/guides/save-ai-conversations-to-obsidian/");
  await expect(page.locator("[data-locale-banner]")).toBeHidden();

  await page.goto("/guides/export-codex-session/");
  await banner.locator("[data-locale-dismiss]").click();
  await expect(banner).toBeHidden();
  await page.reload();
  await expect(page.locator("[data-locale-banner]")).toBeHidden();
  await context.close();
});
