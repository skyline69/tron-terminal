/**
 * Centralized polite live region announcer (Modern Web Guidance pattern).
 */
export function announcePolite(message: string): void {
  const region = document.getElementById("live-announcer");
  if (!region) {
    return;
  }
  region.textContent = "";
  window.setTimeout(() => {
    region.textContent = message;
  }, 40);
}

/**
 * Positions a CSS-transitioned sliding indicator pseudo-element over the active
 * element inside a relative container. Works smoothly in Firefox, Safari, and Chrome.
 */
function syncSlidingIndicator(
  container: HTMLElement,
  activeEl: HTMLElement | null,
  enableTransitionAfter: boolean,
): void {
  if (!activeEl) {
    return;
  }

  const containerRect = container.getBoundingClientRect();
  const activeRect = activeEl.getBoundingClientRect();
  if (activeRect.width === 0 || activeRect.height === 0) {
    return;
  }
  const x = activeRect.left - containerRect.left + container.scrollLeft;
  const y = activeRect.top - containerRect.top + container.scrollTop;

  container.style.setProperty("--ind-x", `${x}px`);
  container.style.setProperty("--ind-y", `${y}px`);
  container.style.setProperty("--ind-w", `${activeRect.width}px`);
  container.style.setProperty("--ind-h", `${activeRect.height}px`);

  if (enableTransitionAfter && container.dataset["indicatorReady"] !== "true") {
    // Wait one frame so initial geometry commits without sliding in from 0,0
    window.requestAnimationFrame(() => {
      container.dataset["indicatorReady"] = "true";
    });
  }
}

/**
 * Accessible tablist controller with selection-follows-focus, Arrow/Home/End keys,
 * hidden="until-found" beforematch sync, cross-browser sliding underline, and smooth panel transitions.
 */
export function initTabs(root: Document | HTMLElement = document): void {
  const containers = root.querySelectorAll<HTMLElement>("[data-tabs]");
  const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)");

  for (const container of containers) {
    const tablist = container.querySelector<HTMLElement>('[role="tablist"]');
    if (!tablist) {
      continue;
    }

    const tabs = Array.from(tablist.querySelectorAll<HTMLButtonElement>('[role="tab"]'));
    const panels = Array.from(container.querySelectorAll<HTMLElement>('[role="tabpanel"]'));

    if (tabs.length === 0 || panels.length === 0) {
      continue;
    }

    const activeAnimations = new WeakMap<HTMLElement, Animation>();

    const getSelectedTab = (): HTMLButtonElement | null =>
      tabs.find((t) => t.getAttribute("aria-selected") === "true") ?? tabs[0] ?? null;

    const updateIndicator = (initial = false): void => {
      syncSlidingIndicator(tablist, getSelectedTab(), initial);
    };

    const selectTab = (targetTab: HTMLButtonElement, moveFocus: boolean): void => {
      const targetId = targetTab.id;
      const alreadySelected = targetTab.getAttribute("aria-selected") === "true";
      const prevIndex = tabs.findIndex((t) => t.getAttribute("aria-selected") === "true");
      const nextIndex = tabs.indexOf(targetTab);
      const slideOffset = prevIndex !== -1 && nextIndex < prevIndex ? -8 : 8;

      for (const tab of tabs) {
        const isSelected = tab === targetTab;
        tab.setAttribute("aria-selected", String(isSelected));
        tab.tabIndex = isSelected ? 0 : -1;
      }

      updateIndicator(false);

      for (const panel of panels) {
        const matches = panel.getAttribute("aria-labelledby") === targetId;
        if (matches) {
          panel.removeAttribute("hidden");
          if (!alreadySelected && !reducedMotion.matches) {
            const body = panel.querySelector<HTMLElement>(".tab-panel-body");
            if (body) {
              activeAnimations.get(body)?.cancel();
              const anim = body.animate(
                [
                  { opacity: 0, transform: `translate3d(${slideOffset}px, 0, 0)` },
                  { opacity: 1, transform: "translate3d(0, 0, 0)" },
                ],
                {
                  duration: 210,
                  easing: "cubic-bezier(0.22, 1, 0.36, 1)",
                },
              );
              activeAnimations.set(body, anim);
            }
          }
        } else {
          panel.setAttribute("hidden", "until-found");
        }
      }

      targetTab.scrollIntoView({ block: "nearest", inline: "nearest" });

      if (moveFocus) {
        targetTab.focus();
      }
    };

    for (const tab of tabs) {
      tab.addEventListener("click", () => {
        selectTab(tab, false);
      });

      tab.addEventListener("keydown", (event: KeyboardEvent) => {
        const currentIndex = tabs.indexOf(tab);
        if (currentIndex === -1) {
          return;
        }

        let nextIndex: number | null = null;
        if (event.key === "ArrowRight") {
          nextIndex = (currentIndex + 1) % tabs.length;
        } else if (event.key === "ArrowLeft") {
          nextIndex = (currentIndex - 1 + tabs.length) % tabs.length;
        } else if (event.key === "Home") {
          nextIndex = 0;
        } else if (event.key === "End") {
          nextIndex = tabs.length - 1;
        }

        if (nextIndex !== null) {
          event.preventDefault();
          const nextTab = tabs[nextIndex];
          if (nextTab) {
            selectTab(nextTab, true);
          }
        }
      });
    }

    for (const panel of panels) {
      panel.addEventListener("beforematch", () => {
        const labelId = panel.getAttribute("aria-labelledby");
        const matchedTab = tabs.find((tab) => tab.id === labelId);
        if (matchedTab) {
          selectTab(matchedTab, false);
        }
      });
    }

    updateIndicator(true);
    const resizeObserver = new ResizeObserver(() => {
      updateIndicator(false);
    });
    resizeObserver.observe(tablist);
    if ("fonts" in document) {
      void document.fonts.ready.then(() => {
        updateIndicator(false);
      });
    }
  }
}

/**
 * Cross-browser sliding selection frame for radio chip groups (e.g. shader pass selector).
 */
export function initSlidingRadioGroups(root: Document | HTMLElement = document): void {
  const groups = root.querySelectorAll<HTMLElement>("[data-sliding-radios]");

  for (const group of groups) {
    const radios = Array.from(group.querySelectorAll<HTMLInputElement>('input[type="radio"]'));
    if (radios.length === 0) {
      continue;
    }

    const getCheckedLabel = (): HTMLElement | null => {
      const checked = radios.find((r) => r.checked) ?? radios[0];
      if (!checked) {
        return null;
      }
      const sibling = checked.nextElementSibling;
      return sibling instanceof HTMLElement ? sibling : null;
    };

    const sync = (initial = false): void => {
      syncSlidingIndicator(group, getCheckedLabel(), initial);
    };

    for (const radio of radios) {
      radio.addEventListener("change", () => {
        sync(false);
      });
    }

    sync(true);
    const resizeObserver = new ResizeObserver(() => {
      sync(false);
    });
    resizeObserver.observe(group);
    if ("fonts" in document) {
      void document.fonts.ready.then(() => {
        sync(false);
      });
    }
  }
}

/**
 * Copy-to-clipboard button controller with keyboard feedback and live region announcement.
 */
export function initCopyButtons(root: Document | HTMLElement = document): void {
  const buttons = root.querySelectorAll<HTMLButtonElement>("[data-copy-target]");

  for (const button of buttons) {
    const labelSpan = button.querySelector<HTMLElement>("[data-copy-label]");
    const originalLabel = labelSpan?.textContent?.trim() || "Copy";
    let resetTimer = 0;

    button.addEventListener("click", () => {
      const targetId = button.dataset["copyTarget"];
      if (!targetId) {
        return;
      }

      const targetEl = document.getElementById(targetId);
      const text = targetEl?.dataset["plain"] ?? targetEl?.textContent?.trim() ?? "";
      if (text.length === 0) {
        return;
      }

      void navigator.clipboard
        .writeText(text)
        .then(() => {
          if (labelSpan) {
            labelSpan.textContent = "Copied";
          }
          announcePolite("Copied to clipboard.");
          window.clearTimeout(resetTimer);
          resetTimer = window.setTimeout(() => {
            if (labelSpan) {
              labelSpan.textContent = originalLabel;
            }
          }, 1800);
        })
        .catch(() => {
          announcePolite("Could not access clipboard. Select the code block to copy.");
        });
    });
  }
}

/**
 * Adds solid surface separation to the fixed header once the visitor scrolls past the top edge.
 */
export function initHeaderScrollState(): void {
  const header = document.querySelector<HTMLElement>("[data-site-header]");
  if (!header) {
    return;
  }

  const update = (): void => {
    header.classList.toggle("is-scrolled", window.scrollY > 24);
  };

  update();
  window.addEventListener("scroll", update, { passive: true });
}
