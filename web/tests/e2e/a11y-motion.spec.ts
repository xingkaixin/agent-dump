import { expect, test } from "@playwright/test";

const locales = [
  {
    name: "English",
    path: "/",
    pauseText: "Pause",
    playText: "Play",
    uriPauseAria: "Pause session URI ticker",
    uriPlayAria: "Play session URI ticker",
    capPauseAria: "Pause capability walkthrough",
    capPlayAria: "Play capability walkthrough",
    capTablistName: "Four moves for everything after the chat ends.",
    browsePauseAria: "Pause terminal demo",
    browsePlayAria: "Play terminal demo",
    sessionsLabel: "Demo sessions",
    paneBodyPrefix: "Transcript pane:",
    paneListPrefix: "Sessions pane:",
    soundLabel: "Sound effects",
    darkThemeLabel: "Dark theme",
  },
  {
    name: "Chinese",
    path: "/zh/",
    pauseText: "暂停",
    playText: "播放",
    uriPauseAria: "暂停会话 URI 滚动演示",
    uriPlayAria: "播放会话 URI 滚动演示",
    capPauseAria: "暂停功能演示自动切换",
    capPlayAria: "播放功能演示自动切换",
    capTablistName: "四个动作，覆盖一段对话的后半生。",
    browsePauseAria: "暂停终端演示",
    browsePlayAria: "播放终端演示",
    sessionsLabel: "演示会话列表",
    paneBodyPrefix: "正文栏：",
    paneListPrefix: "会话栏：",
    soundLabel: "交互音效",
    darkThemeLabel: "深色主题",
  },
  {
    name: "Japanese",
    path: "/ja/",
    pauseText: "一時停止",
    playText: "再生",
    uriPauseAria: "セッション URI ティッカーを一時停止",
    uriPlayAria: "セッション URI ティッカーを再生",
    capPauseAria: "機能デモの自動切替を一時停止",
    capPlayAria: "機能デモの自動切替を再生",
    capTablistName: "対話が終わったあとの、4つの使い方。",
    browsePauseAria: "ターミナルデモを一時停止",
    browsePlayAria: "ターミナルデモを再生",
    sessionsLabel: "デモセッション一覧",
    paneBodyPrefix: "本文ペイン：",
    paneListPrefix: "セッションペイン：",
    soundLabel: "効果音",
    darkThemeLabel: "ダークテーマ",
  },
] as const;

test.beforeEach(async ({ page }) => {
  await page.route("https://umami.xingkaixin.me/**", (route) => route.abort());
});

for (const locale of locales) {
  test(`${locale.name} landing page exposes accessible Pause/Play controls and BrowseDemo ARIA semantics`, async ({
    page,
  }) => {
    await page.goto(locale.path);

    // 0. Header sound and theme toggles keep invariant noun labels with synced aria-pressed
    const soundToggle = page.locator("[data-sound-toggle]");
    await expect(soundToggle).toBeVisible();
    await expect(soundToggle).toHaveAttribute("aria-label", locale.soundLabel);
    await expect(soundToggle).toHaveAttribute("title", locale.soundLabel);
    await expect(soundToggle).toHaveAttribute("aria-pressed", "true");

    await soundToggle.click();
    await expect(soundToggle).toHaveAttribute("aria-pressed", "false");
    await expect(soundToggle).toHaveAttribute("aria-label", locale.soundLabel);
    await expect(soundToggle).toHaveAttribute("title", locale.soundLabel);

    await soundToggle.click();
    await expect(soundToggle).toHaveAttribute("aria-pressed", "true");
    await expect(soundToggle).toHaveAttribute("aria-label", locale.soundLabel);
    await expect(soundToggle).toHaveAttribute("title", locale.soundLabel);

    const themeToggle = page.locator("[data-theme-toggle]");
    await expect(themeToggle).toBeVisible();
    await expect(themeToggle).toHaveAttribute("aria-label", locale.darkThemeLabel);
    await expect(themeToggle).toHaveAttribute("title", locale.darkThemeLabel);
    await expect(themeToggle).toHaveAttribute("aria-pressed", "false");
    await expect(page.locator("html")).toHaveAttribute("data-theme", "light");

    await themeToggle.click();
    await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
    await expect(themeToggle).toHaveAttribute("aria-pressed", "true");
    await expect(themeToggle).toHaveAttribute("aria-label", locale.darkThemeLabel);
    await expect(themeToggle).toHaveAttribute("title", locale.darkThemeLabel);

    await themeToggle.click();
    await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
    await expect(themeToggle).toHaveAttribute("aria-pressed", "false");
    await expect(themeToggle).toHaveAttribute("aria-label", locale.darkThemeLabel);
    await expect(themeToggle).toHaveAttribute("title", locale.darkThemeLabel);

    // 1. Providers URI ticker pause/play control
    const uriBox = page.locator("[data-uri-ticker]");
    await uriBox.scrollIntoViewIfNeeded();
    const uriToggle = uriBox.locator("[data-motion-toggle]");
    await expect(uriToggle).toBeVisible();
    await expect(uriToggle).toHaveAttribute("type", "button");
    await expect(uriToggle).toHaveAttribute("aria-label", locale.uriPauseAria);
    await expect(uriToggle).toContainText(locale.pauseText);
    await expect(uriBox).toHaveAttribute("data-motion-state", "playing");

    const uriBoxRect = await uriToggle.boundingBox();
    expect(Math.round(uriBoxRect?.width ?? 0)).toBeGreaterThanOrEqual(44);
    expect(Math.round(uriBoxRect?.height ?? 0)).toBeGreaterThanOrEqual(44);

    await uriToggle.click();
    await expect(uriBox).toHaveAttribute("data-motion-state", "paused");
    await expect(uriToggle).toHaveAttribute("aria-label", locale.uriPlayAria);
    await expect(uriToggle).toContainText(locale.playText);
    const pausedPlayState = await uriBox
      .locator(".tick ul")
      .first()
      .evaluate((el) => getComputedStyle(el).animationPlayState);
    expect(pausedPlayState).toBe("paused");

    await uriToggle.click();
    await expect(uriBox).toHaveAttribute("data-motion-state", "playing");
    await expect(uriToggle).toHaveAttribute("aria-label", locale.uriPauseAria);
    const resumedPlayState = await uriBox
      .locator(".tick ul")
      .first()
      .evaluate((el) => getComputedStyle(el).animationPlayState);
    expect(resumedPlayState).toBe("running");

    // 2. CapabilityDemo pause/play control
    const capBox = page.locator("[data-cap-demo]");
    await capBox.scrollIntoViewIfNeeded();
    const capToggle = capBox.locator("[data-motion-toggle]");
    await expect(capToggle).toBeVisible();
    await expect(capToggle).toHaveAttribute("aria-label", locale.capPauseAria);
    const capRect = await capToggle.boundingBox();
    expect(Math.round(capRect?.width ?? 0)).toBeGreaterThanOrEqual(44);
    expect(Math.round(capRect?.height ?? 0)).toBeGreaterThanOrEqual(44);

    await capToggle.click();
    await expect(capBox).toHaveAttribute("data-motion-state", "paused");
    await expect(capToggle).toHaveAttribute("aria-label", locale.capPlayAria);
    await expect(capBox.locator('[data-cap-tab="0"]')).toHaveAttribute(
      "aria-selected",
      "true",
    );
    const capProgState = await capBox
      .locator('[data-cap-tab="0"] .prog i')
      .evaluate((el) => getComputedStyle(el).animationPlayState);
    expect(capProgState).toBe("paused");

    await capToggle.click();
    await expect(capBox).toHaveAttribute("data-motion-state", "playing");
    await expect(capToggle).toHaveAttribute("aria-label", locale.capPauseAria);

    // CapabilityDemo tablist accessible name, roving tabindex, and keyboard navigation
    const capTablist = capBox.locator('[role="tablist"]');
    const capTabs = capBox.locator('[role="tab"]');
    const capPanel = capBox.locator('[role="tabpanel"]');
    await expect(capTablist).toHaveAttribute("aria-orientation", "vertical");
    await expect(capTablist).toHaveAttribute("aria-labelledby", "capabilities-heading");
    await expect(capTablist).toHaveAccessibleName(locale.capTablistName);
    await expect(capTabs.nth(0)).toHaveAttribute("tabindex", "0");
    await expect(capTabs.nth(1)).toHaveAttribute("tabindex", "-1");
    await expect(capTabs.nth(2)).toHaveAttribute("tabindex", "-1");
    await expect(capTabs.nth(3)).toHaveAttribute("tabindex", "-1");

    await capTabs.nth(0).focus();
    await page.keyboard.press("ArrowDown");
    await expect(capTabs.nth(1)).toBeFocused();
    await expect(capTabs.nth(1)).toHaveAttribute("aria-selected", "true");
    await expect(capTabs.nth(1)).toHaveAttribute("tabindex", "0");
    await expect(capTabs.nth(0)).toHaveAttribute("aria-selected", "false");
    await expect(capTabs.nth(0)).toHaveAttribute("tabindex", "-1");
    await expect(capPanel).toHaveAttribute("aria-labelledby", "capability-tab-1");
    await expect(capBox.locator('[data-cap-pane="1"]')).toBeVisible();
    await expect(capBox).toHaveAttribute("data-motion-state", "paused");
    await expect(capToggle).toHaveAttribute("aria-label", locale.capPlayAria);

    await page.keyboard.press("End");
    await expect(capTabs.nth(3)).toBeFocused();
    await expect(capTabs.nth(3)).toHaveAttribute("aria-selected", "true");
    await expect(capTabs.nth(3)).toHaveAttribute("tabindex", "0");
    await expect(capTabs.nth(1)).toHaveAttribute("tabindex", "-1");
    await expect(capBox.locator('[data-cap-pane="3"]')).toBeVisible();

    await page.keyboard.press("ArrowDown");
    await expect(capTabs.nth(0)).toBeFocused();
    await expect(capTabs.nth(0)).toHaveAttribute("aria-selected", "true");
    await expect(capTabs.nth(0)).toHaveAttribute("tabindex", "0");
    await expect(capTabs.nth(3)).toHaveAttribute("tabindex", "-1");

    await page.keyboard.press("ArrowUp");
    await expect(capTabs.nth(3)).toBeFocused();
    await expect(capTabs.nth(3)).toHaveAttribute("aria-selected", "true");
    await expect(capTabs.nth(3)).toHaveAttribute("tabindex", "0");
    await expect(capTabs.nth(0)).toHaveAttribute("tabindex", "-1");

    await page.keyboard.press("Home");
    await expect(capTabs.nth(0)).toBeFocused();
    await expect(capTabs.nth(0)).toHaveAttribute("aria-selected", "true");
    await expect(capTabs.nth(0)).toHaveAttribute("tabindex", "0");
    await expect(capTabs.nth(3)).toHaveAttribute("tabindex", "-1");
    await expect(capPanel).toHaveAttribute("aria-labelledby", "capability-tab-0");
    await expect(capBox.locator('[data-cap-pane="0"]')).toBeVisible();

    // 3. BrowseDemo pause/play, live-region gating, and listbox/option ARIA
    const browse = page.locator("[data-browse-demo]");
    await browse.scrollIntoViewIfNeeded();
    const browseToggle = browse.locator("[data-motion-toggle]");
    const statusEl = browse.locator("[data-bd-status]");
    const screen = browse.locator("[data-bd-screen]");
    const listbox = browse.locator('[role="listbox"]');

    await expect(browseToggle).toBeVisible();
    await expect(browseToggle).toHaveAttribute("aria-label", locale.browsePauseAria);
    const browseRect = await browseToggle.boundingBox();
    expect(Math.round(browseRect?.width ?? 0)).toBeGreaterThanOrEqual(44);
    expect(Math.round(browseRect?.height ?? 0)).toBeGreaterThanOrEqual(44);

    // During autoplay, aria-live must stay "off"
    await expect(statusEl).toHaveAttribute("aria-live", "off");
    await expect(listbox).toHaveAttribute("aria-label", locale.sessionsLabel);

    // Pause autoplay via button
    await browseToggle.click();
    await expect(browse).toHaveAttribute("data-motion-state", "paused");
    await expect(browseToggle).toHaveAttribute("aria-label", locale.browsePlayAria);

    // Reset via Replay, then pause immediately so we test from option 0 deterministically
    await browse.locator("[data-bd-replay]").click();
    await expect(browse).toHaveAttribute("data-motion-state", "playing");
    await expect(statusEl).toHaveAttribute("aria-live", "off");
    await browseToggle.click();
    await expect(browse).toHaveAttribute("data-motion-state", "paused");

    // Keyboard navigation updates aria-selected, aria-activedescendant, and polite live region
    await screen.focus();
    await expect(screen).toHaveAttribute("aria-activedescendant", "bd-opt-0");
    await expect(browse.locator("#bd-opt-0")).toHaveAttribute("role", "option");
    await expect(browse.locator("#bd-opt-0")).toHaveAttribute("aria-selected", "true");

    await page.keyboard.press("ArrowDown");
    await expect(screen).toHaveAttribute("aria-activedescendant", "bd-opt-1");
    await expect(browse.locator("#bd-opt-0")).toHaveAttribute("aria-selected", "false");
    await expect(browse.locator("#bd-opt-1")).toHaveAttribute("aria-selected", "true");
    await expect(statusEl).toHaveAttribute("aria-live", "polite");
    await expect(statusEl).toContainText("2/");

    // Pane switch announces transcript pane and clears activedescendant
    await page.keyboard.press("ArrowRight");
    await expect(screen).not.toHaveAttribute("aria-activedescendant");
    await expect(statusEl).toHaveAttribute("aria-live", "polite");
    await expect(statusEl).toContainText(locale.paneBodyPrefix);

    // Switch back to sessions pane
    await page.keyboard.press("ArrowLeft");
    await expect(screen).toHaveAttribute("aria-activedescendant", "bd-opt-1");
    await expect(statusEl).toHaveAttribute("aria-live", "polite");
    await expect(statusEl).toContainText(locale.paneListPrefix);

    // Resume autoplay from paused state switches aria-live back to "off"
    await browseToggle.click();
    await expect(browse).toHaveAttribute("data-motion-state", "playing");
    await expect(statusEl).toHaveAttribute("aria-live", "off");
  });
}

test("prefers-reduced-motion: reduce loads all three widgets paused with functional Play buttons", async ({
  page,
}) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  await page.goto("/");

  const uriBox = page.locator("[data-uri-ticker]");
  const capBox = page.locator("[data-cap-demo]");
  const browse = page.locator("[data-browse-demo]");

  // All three start paused
  await expect(uriBox).toHaveAttribute("data-motion-state", "paused");
  await expect(uriBox.locator("[data-motion-toggle]")).toHaveAttribute(
    "aria-label",
    "Play session URI ticker",
  );

  await expect(capBox).toHaveAttribute("data-motion-state", "paused");
  await expect(capBox.locator("[data-motion-toggle]")).toHaveAttribute(
    "aria-label",
    "Play capability walkthrough",
  );

  await expect(browse).toHaveAttribute("data-motion-state", "paused");
  await expect(browse.locator("[data-motion-toggle]")).toHaveAttribute(
    "aria-label",
    "Play terminal demo",
  );

  // Clicking Play activates each widget on demand
  await uriBox.scrollIntoViewIfNeeded();
  await uriBox.locator("[data-motion-toggle]").click();
  await expect(uriBox).toHaveAttribute("data-motion-state", "playing");
  const uriAnim = await uriBox
    .locator(".tick ul")
    .first()
    .evaluate((el) => ({
      name: getComputedStyle(el).animationName,
      state: getComputedStyle(el).animationPlayState,
    }));
  expect(uriAnim.name).toBe("roll");
  expect(uriAnim.state).toBe("running");

  await capBox.scrollIntoViewIfNeeded();
  await capBox.locator("[data-motion-toggle]").click();
  await expect(capBox).toHaveAttribute("data-motion-state", "playing");
  await expect(capBox.locator('[data-cap-tab="0"] .prog')).toBeVisible();

  await browse.scrollIntoViewIfNeeded();
  await browse.locator("[data-motion-toggle]").click();
  await expect(browse).toHaveAttribute("data-motion-state", "playing");
  await expect(browse.locator("[data-bd-status]")).toHaveAttribute("aria-live", "off");
});

test("sound toggle defaults on, persists mute, respects reduced motion, and stays silent on load", async ({
  page,
}) => {
  await page.addInitScript(() => {
    let created = 0;
    const Native = window.AudioContext;
    if (Native) {
      window.AudioContext = new Proxy(Native, {
        construct(target, args) {
          created += 1;
          return new target(...args);
        },
      });
    }
    (window as unknown as { __audioCreated?: () => number }).__audioCreated = () => created;
  });

  await page.goto("/");
  const toggle = page.locator("[data-sound-toggle]");
  await expect(toggle).toBeVisible();
  await expect(page.locator("html")).toHaveAttribute("data-sound", "on");
  await expect(toggle).toHaveAttribute("aria-pressed", "true");
  await expect(toggle).toHaveAttribute("aria-label", "Sound effects");

  // Autoplay widgets must not create an AudioContext before a user gesture
  await page.waitForTimeout(900);
  expect(
    await page.evaluate(() => (window as unknown as { __audioCreated: () => number }).__audioCreated()),
  ).toBe(0);

  // User interaction synthesizes sound
  await page.locator('[data-hero-mode="agent"]').click();
  expect(
    await page.evaluate(() => (window as unknown as { __audioCreated: () => number }).__audioCreated()),
  ).toBe(1);

  // Muting persists across reloads
  await toggle.click();
  await expect(page.locator("html")).toHaveAttribute("data-sound", "off");
  await expect(toggle).toHaveAttribute("aria-pressed", "false");
  await expect(toggle).toHaveAttribute("aria-label", "Sound effects");
  await page.reload();
  await expect(page.locator("html")).toHaveAttribute("data-sound", "off");
  await expect(toggle).toHaveAttribute("aria-pressed", "false");
  await expect(toggle).toHaveAttribute("aria-label", "Sound effects");

  // Reduced motion defaults to muted when no explicit preference is stored
  await page.evaluate(() => localStorage.removeItem("agent-dump-sound"));
  await page.emulateMedia({ reducedMotion: "reduce" });
  await page.reload();
  await expect(page.locator("html")).toHaveAttribute("data-sound", "off");
  await expect(toggle).toHaveAttribute("aria-pressed", "false");
  await expect(toggle).toHaveAttribute("aria-label", "Sound effects");
});

test("header toggles reflect initial prefers-color-scheme: dark and prefers-reduced-motion: reduce", async ({
  page,
}) => {
  await page.emulateMedia({ colorScheme: "dark", reducedMotion: "reduce" });
  for (const locale of locales) {
    await page.goto(locale.path);
    const themeToggle = page.locator("[data-theme-toggle]");
    const soundToggle = page.locator("[data-sound-toggle]");

    await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
    await expect(themeToggle).toHaveAttribute("aria-pressed", "true");
    await expect(themeToggle).toHaveAttribute("aria-label", locale.darkThemeLabel);

    await expect(page.locator("html")).toHaveAttribute("data-sound", "off");
    await expect(soundToggle).toHaveAttribute("aria-pressed", "false");
    await expect(soundToggle).toHaveAttribute("aria-label", locale.soundLabel);
  }
});
