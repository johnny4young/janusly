// Interactive behavior for the marketing site: theme toggle, mobile menu,
// sticky header state, active-section scroll spy, product tour filters,
// screenshot lightbox, and command copy buttons.
// Served from public/ so the strict CSP (script-src 'self') admits it cleanly.
(function () {
  var header = document.querySelector('[data-site-header]');
  var toggle = document.getElementById('nav-toggle');
  var menu = document.getElementById('mobile-nav');

  // Theme switcher synced with <html data-theme> and localStorage('janusly:theme')
  var themeButtons = Array.prototype.slice.call(
    document.querySelectorAll('[data-theme-toggle]')
  );

  function currentTheme() {
    return document.documentElement.dataset.theme === 'dark' ? 'dark' : 'light';
  }

  function syncThemeButtons() {
    var dark = currentTheme() === 'dark';
    themeButtons.forEach(function (btn) {
      var label = dark
        ? btn.getAttribute('data-light-label')
        : btn.getAttribute('data-dark-label');
      if (label) btn.setAttribute('aria-label', label);
    });
  }

  function applyTheme(next, persist) {
    document.documentElement.dataset.theme = next;
    if (persist) {
      try {
        window.localStorage.setItem('janusly:theme', next);
      } catch (_err) {
        // Ignore storage errors in private browsing modes.
      }
    }
    syncThemeButtons();
  }

  themeButtons.forEach(function (btn) {
    btn.addEventListener('click', function () {
      var next = currentTheme() === 'dark' ? 'light' : 'dark';
      applyTheme(next, true);
    });
  });

  if (typeof window.matchMedia === 'function') {
    var darkMq = window.matchMedia('(prefers-color-scheme: dark)');
    var onSystemChange = function (e) {
      var stored = null;
      try {
        stored = window.localStorage.getItem('janusly:theme');
      } catch (_err) {
        stored = null;
      }
      if (!stored || stored === 'system') {
        applyTheme(e.matches ? 'dark' : 'light', false);
      }
    };
    if (typeof darkMq.addEventListener === 'function') {
      darkMq.addEventListener('change', onSystemChange);
    }
  }
  syncThemeButtons();

  function setMenuOpen(open) {
    if (!toggle || !menu) return;
    toggle.setAttribute('aria-expanded', String(open));
    var nextLabel = open
      ? toggle.getAttribute('data-close-label')
      : toggle.getAttribute('data-open-label');
    if (nextLabel) toggle.setAttribute('aria-label', nextLabel);
    menu.hidden = !open;
  }

  if (toggle && menu) {
    toggle.addEventListener('click', function () {
      var expanded = toggle.getAttribute('aria-expanded') === 'true';
      setMenuOpen(!expanded);
    });

    menu.addEventListener('click', function (event) {
      var target = event.target;
      if (target && target.closest && target.closest('a')) {
        setMenuOpen(false);
      }
    });

    document.addEventListener('keydown', function (event) {
      if (event.key === 'Escape' && toggle.getAttribute('aria-expanded') === 'true') {
        setMenuOpen(false);
        toggle.focus();
      }
    });

    document.addEventListener('click', function (event) {
      if (toggle.getAttribute('aria-expanded') !== 'true') return;
      var target = event.target;
      if (header && target instanceof Node && !header.contains(target)) {
        setMenuOpen(false);
      }
    });

    var desktopMq = window.matchMedia('(min-width: 1081px)');
    if (typeof desktopMq.addEventListener === 'function') {
      desktopMq.addEventListener('change', function (e) {
        if (e.matches) setMenuOpen(false);
      });
    }
  }

  // rAF-throttled read-then-write sticky header state + scroll spy
  var navLinks = Array.prototype.slice.call(
    document.querySelectorAll('.primary-nav a[href^="#"]')
  );
  var sections = navLinks
    .map(function (link) {
      var id = link.getAttribute('href').slice(1);
      var el = id ? document.getElementById(id) : null;
      return el ? { link: link, el: el } : null;
    })
    .filter(Boolean);

  var rafId = 0;

  function syncScroll() {
    rafId = 0;
    // Batch all layout reads before any DOM writes to avoid forced synchronous reflow.
    var y = window.scrollY || 0;
    var probe = y + 140;
    var active = null;
    for (var i = 0; i < sections.length; i++) {
      var top = sections[i].el.getBoundingClientRect().top + y;
      if (top <= probe) {
        active = sections[i];
      }
    }
    var pendingReveals = typeof collectVisibleReveals === 'function' ? collectVisibleReveals() : [];

    if (header) {
      header.classList.toggle('is-scrolled', y > 12);
    }
    for (var j = 0; j < sections.length; j++) {
      if (active && sections[j] === active) {
        sections[j].link.setAttribute('aria-current', 'location');
      } else {
        sections[j].link.removeAttribute('aria-current');
      }
    }
    for (var k = 0; k < pendingReveals.length; k++) {
      pendingReveals[k].classList.add('is-in');
      if (revealObserver) revealObserver.unobserve(pendingReveals[k]);
    }
  }

  window.addEventListener(
    'scroll',
    function () {
      if (!rafId) {
        rafId = window.requestAnimationFrame(syncScroll);
      }
    },
    { passive: true }
  );
  syncScroll();

  // Scroll reveal, skipped under reduced motion
  var revealEls = Array.prototype.slice.call(document.querySelectorAll('[data-reveal]'));
  var calm = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  var revealObserver = null;

  function collectVisibleReveals() {
    if (!revealEls) return [];
    var cutoff = window.innerHeight * 1.05;
    var ready = [];
    for (var i = 0; i < revealEls.length; i++) {
      var el = revealEls[i];
      if (el.classList.contains('is-in')) continue;
      if (el.getBoundingClientRect().top <= cutoff) {
        ready.push(el);
      }
    }
    return ready;
  }

  function revealVisibleNow() {
    var ready = collectVisibleReveals();
    for (var i = 0; i < ready.length; i++) {
      ready[i].classList.add('is-in');
      if (revealObserver) revealObserver.unobserve(ready[i]);
    }
  }

  if (revealEls.length && !calm && 'IntersectionObserver' in window) {
    document.documentElement.classList.add('reveal-on');
    revealObserver = new IntersectionObserver(
      function (entries) {
        entries.forEach(function (entry) {
          if (entry.isIntersecting) {
            entry.target.classList.add('is-in');
            revealObserver.unobserve(entry.target);
          }
        });
      },
      { rootMargin: '0px 0px -6% 0px', threshold: 0.04 }
    );
    revealEls.forEach(function (el) {
      revealObserver.observe(el);
    });
    revealVisibleNow();
  }

  // Interactive ProductTour category filters
  var filterBar = document.querySelector('[data-tour-filters]');
  var tourGrid = document.querySelector('[data-tour-grid]');
  if (filterBar && tourGrid) {
    var filterButtons = Array.prototype.slice.call(
      filterBar.querySelectorAll('[data-tour-filter]')
    );
    var cards = Array.prototype.slice.call(
      tourGrid.querySelectorAll('[data-screen-category]')
    );
    var statusEl = filterBar.querySelector('[data-tour-status]');
    var statusTemplate = filterBar.getAttribute('data-status-template') || '{count}';

    filterButtons.forEach(function (btn) {
      btn.addEventListener('click', function () {
        var selected = btn.getAttribute('data-tour-filter') || 'all';
        var visible = 0;

        filterButtons.forEach(function (other) {
          var isCurrent = other === btn;
          other.classList.toggle('is-active', isCurrent);
          other.setAttribute('aria-pressed', String(isCurrent));
        });

        cards.forEach(function (card) {
          var match =
            selected === 'all' || card.getAttribute('data-screen-category') === selected;
          card.hidden = !match;
          if (match) {
            card.classList.add('is-in');
            visible++;
          }
        });

        tourGrid.setAttribute('data-count', String(visible));
        if (statusEl) {
          var filterName = (btn.textContent || '').trim();
          statusEl.textContent = statusTemplate
            .replace('{filter}', filterName)
            .replace('{count}', String(visible));
        }
      });
    });
  }

  // Accessible screenshot lightbox (<dialog>)
  var dialog = document.getElementById('screen-lightbox');
  var dialogImg = dialog ? dialog.querySelector('[data-lightbox-img]') : null;
  var dialogTitle = dialog ? dialog.querySelector('[data-lightbox-title]') : null;
  var dialogCaption = dialog ? dialog.querySelector('[data-lightbox-caption]') : null;
  var dialogClose = dialog ? dialog.querySelector('[data-lightbox-close]') : null;
  var lastTrigger = null;

  if (dialog && dialogImg && typeof dialog.showModal === 'function') {
    var triggers = document.querySelectorAll('[data-lightbox-trigger]');
    Array.prototype.forEach.call(triggers, function (btn) {
      btn.addEventListener('click', function () {
        lastTrigger = btn;
        dialogImg.setAttribute('src', btn.getAttribute('data-full-src') || '');
        dialogImg.setAttribute('alt', btn.getAttribute('data-full-alt') || '');
        if (dialogTitle) dialogTitle.textContent = btn.getAttribute('data-full-title') || '';
        if (dialogCaption) dialogCaption.textContent = btn.getAttribute('data-full-caption') || '';
        document.documentElement.style.overflow = 'hidden';
        dialog.showModal();
      });
    });

    if (dialogClose) {
      dialogClose.addEventListener('click', function () {
        dialog.close();
      });
    }

    dialog.addEventListener('click', function (event) {
      if (event.target === dialog) {
        dialog.close();
      }
    });

    dialog.addEventListener('close', function () {
      document.documentElement.style.overflow = '';
      dialogImg.removeAttribute('src');
      if (lastTrigger && typeof lastTrigger.focus === 'function') {
        lastTrigger.focus();
      }
    });
  }

  // Copy CLI command buttons with fallback and polite live announcement
  var copyButtons = Array.prototype.slice.call(document.querySelectorAll('[data-copy-cmd]'));
  copyButtons.forEach(function (copyBtn) {
    var container = copyBtn.parentElement;
    var copyLive = container ? container.querySelector('[data-copy-live]') : null;
    var resetTimer = null;

    function announceCopied() {
      var idleText = copyBtn.getAttribute('data-label-idle') || '';
      var doneText = copyBtn.getAttribute('data-label-done') || '';
      var labelNode = copyBtn.querySelector('[data-copy-label]');
      if (labelNode && doneText) labelNode.textContent = doneText;
      if (copyLive && doneText) copyLive.textContent = doneText;
      copyBtn.setAttribute('data-copied', 'true');
      if (resetTimer) clearTimeout(resetTimer);
      resetTimer = setTimeout(function () {
        if (labelNode && idleText) labelNode.textContent = idleText;
        if (copyLive) copyLive.textContent = '';
        copyBtn.removeAttribute('data-copied');
      }, 1800);
    }

    function fallbackCopy(text) {
      var area = document.createElement('textarea');
      area.value = text;
      area.setAttribute('readonly', '');
      area.style.position = 'fixed';
      area.style.opacity = '0';
      document.body.appendChild(area);
      area.select();
      var ok = false;
      try {
        ok = document.execCommand('copy');
      } catch (_err) {
        ok = false;
      }
      document.body.removeChild(area);
      if (ok) announceCopied();
    }

    copyBtn.addEventListener('click', function () {
      var cmd = copyBtn.getAttribute('data-copy-cmd') || '';
      if (!cmd) return;
      if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
        navigator.clipboard
          .writeText(cmd)
          .then(announceCopied)
          .catch(function () {
            fallbackCopy(cmd);
          });
      } else {
        fallbackCopy(cmd);
      }
    });
  });
})();
