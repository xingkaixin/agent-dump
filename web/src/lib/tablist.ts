export function bindTablistArrows(tabs: HTMLButtonElement[], vertical = false) {
  if (tabs.length === 0) return;
  const nextKey = vertical ? "ArrowDown" : "ArrowRight";
  const prevKey = vertical ? "ArrowUp" : "ArrowLeft";
  tabs.forEach((tab, idx) => {
    tab.addEventListener("keydown", (event) => {
      if (event.altKey || event.ctrlKey || event.metaKey) return;
      let targetIndex: number | null = null;
      if (event.key === nextKey) {
        targetIndex = (idx + 1) % tabs.length;
      } else if (event.key === prevKey) {
        targetIndex = (idx - 1 + tabs.length) % tabs.length;
      } else if (event.key === "Home") {
        targetIndex = 0;
      } else if (event.key === "End") {
        targetIndex = tabs.length - 1;
      }
      if (targetIndex === null) return;
      event.preventDefault();
      const next = tabs[targetIndex];
      next.focus();
      next.click();
    });
  });
}
