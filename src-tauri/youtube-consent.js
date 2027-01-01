// Installed only on Muninn's disposable, anonymous YouTube browsing pages.
// The EU consent lightbox can appear after the search results have rendered.
(() => {
  'use strict';
  if (window !== window.top || location.protocol !== 'https:' ||
      !['www.youtube.com', 'youtube.com', 'm.youtube.com', 'music.youtube.com'].includes(location.host)) return;

  const marker = 'muninn.yt.declined';
  // Submitting the choice can reload the page. Bound retries if storage is blocked.
  try {
    if (Date.now() - Number(sessionStorage.getItem(marker)) < 30000) return;
  } catch (_) {}
  let attempts = 0;
  function decline() {
    const dialog = document.querySelector('ytd-consent-bump-v2-lightbox');
    if (dialog) {
      // Use YouTube's localized rejection label, never button order or styling.
      const choice = window.ytInitialData?.interstitial?.consentBumpV2Renderer?.disableP13nButton?.buttonRenderer;
      const label = choice?.text?.simpleText;
      const buttons = Array.from(dialog.querySelectorAll('button')).filter(button => {
        const text = button.textContent.trim();
        return !button.disabled && button.getClientRects().length &&
          (label ? text === label : /^(Reject all|Afvis alle)$/i.test(text));
      });
      if (buttons.length === 1) {
        try { sessionStorage.setItem(marker, String(Date.now())); } catch (_) {}
        buttons[0].click();
        return;
      }
    }
    if (++attempts < 50) setTimeout(decline, attempts < 10 ? 100 : 250);
  }
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', decline, { once: true });
  } else decline();
})();
