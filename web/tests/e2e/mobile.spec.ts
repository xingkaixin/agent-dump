import { expect, test } from "@playwright/test";

test.beforeEach(async ({ page }) => {
  await page.route("https://umami.xingkaixin.me/**", (route) => route.abort());
});

test("PWA manifest and icons are served and valid", async ({ request }) => {
  const res = await request.get("/manifest.webmanifest");
  expect(res.ok()).toBe(true);
  const manifest = await res.json();
  expect(manifest.short_name.length).toBeLessThanOrEqual(12);
  expect(manifest.display).toBe("standalone");
  for (const icon of manifest.icons as { src: string }[]) {
    expect((await request.get(icon.src)).ok(), icon.src).toBe(true);
  }
  expect((await request.get("/assets/apple-touch-icon.png")).ok()).toBe(true);
});

test.describe("mobile viewport", () => {
  test.use({ viewport: { width: 390, height: 844 } });

  test("landing page has no horizontal clipping and folds the bottom dock on scroll", async ({
    page,
  }) => {
    await page.goto("/zh/");
    await expect(page.locator("header .brand span")).toBeVisible();

    const metrics = await page.evaluate(() => {
      const feat = document.querySelector(".feat");
      const footerShell = document.querySelector(".ftr-shell");
      return {
        docOverflow: document.documentElement.scrollWidth > window.innerWidth,
        featOverflow: feat ? feat.scrollWidth > feat.clientWidth + 1 : false,
        tapHighlight: getComputedStyle(document.documentElement).getPropertyValue(
          "-webkit-tap-highlight-color",
        ),
        footerPaddingBottom: footerShell
          ? Number.parseFloat(getComputedStyle(footerShell).paddingBottom)
          : 0,
      };
    });
    expect(metrics.docOverflow).toBe(false);
    expect(metrics.featOverflow).toBe(false);
    expect(metrics.tapHighlight).toBe("rgba(0, 0, 0, 0)");
    expect(metrics.footerPaddingBottom).toBeGreaterThanOrEqual(100);

    const dock = page.locator('[data-mobile-dock="tabs"]');
    await expect(dock).toBeVisible();
    await expect(dock).not.toHaveClass(/is-folded/);

    await page.evaluate(() => window.scrollTo(0, 260));
    await expect(dock).toHaveClass(/is-folded/);

    await page.locator("[data-dock-pill]").click();
    await expect(dock).not.toHaveClass(/is-folded/);

    // Re-tapping active #install tab keeps the reader at #install instead of jumping to top.
    const installTab = dock.locator('[data-dock-tab="install"]');
    await installTab.click();
    await expect(installTab).toHaveClass(/is-active/);
    const yAtInstall = await page.evaluate(() => window.scrollY);
    expect(yAtInstall).toBeGreaterThan(200);
    await installTab.click();
    await expect
      .poll(() => page.evaluate(() => window.scrollY))
      .toBeGreaterThan(200);
  });

  test("guide index prevents iOS input zoom and avoids double-sticky overhead", async ({
    page,
  }) => {
    await page.goto("/zh/guides/");
    const info = await page.evaluate(() => {
      const input = document.querySelector(".search input");
      const bar = document.querySelector(".bar");
      return {
        fontSize: input ? Number.parseFloat(getComputedStyle(input).fontSize) : 0,
        barPosition: bar ? getComputedStyle(bar).position : "",
        docOverflow: document.documentElement.scrollWidth > window.innerWidth,
      };
    });
    expect(info.fontSize).toBeGreaterThanOrEqual(16);
    expect(info.barPosition).toBe("static");
    expect(info.docOverflow).toBe(false);
  });

  test("guide detail collapses TOC and exposes circular prev/next bottom bar", async ({
    page,
  }) => {
    await page.goto("/zh/guides/export-claude-code-conversations/");

    const tocToggle = page.locator("[data-toc-toggle]");
    const tocPanel = page.locator("#guide-toc-panel");
    await expect(tocToggle).toBeVisible();
    await expect(tocPanel).toBeHidden();
    await tocToggle.click();
    await expect(tocPanel).toBeVisible();

    const pnDock = page.locator('[data-mobile-dock="prevnext"]');
    await expect(pnDock).toBeVisible();
    await expect(pnDock.locator(".mdock-pn-key.prev")).toHaveAttribute("href", /^\/zh\/guides\//);
    await expect(pnDock.locator(".mdock-pn-key.next")).toHaveAttribute("href", /^\/zh\/guides\//);

    const progressTop = await page.evaluate(() =>
      Number.parseFloat(
        getComputedStyle(document.querySelector(".reading-progress")!).top,
      ),
    );
    expect(progressTop).toBeGreaterThanOrEqual(68);
  });
});
