// Waitlist signup controller with privacy-first lazy Turnstile loading.
// Served from public/scripts/ so the strict CSP admits it without inline scripts.
(function () {
  var TURNSTILE_SRC = 'https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit';
  var turnstileLoader = null;

  function loadTurnstileScript() {
    if (window.turnstile && typeof window.turnstile.render === 'function') {
      return Promise.resolve(window.turnstile);
    }
    if (turnstileLoader) {
      return turnstileLoader;
    }

    turnstileLoader = new Promise(function (resolve, reject) {
      var existing = document.querySelector('script[src="' + TURNSTILE_SRC + '"]');
      var script = existing || document.createElement('script');

      function onLoad() {
        if (window.turnstile && typeof window.turnstile.render === 'function') {
          resolve(window.turnstile);
        } else {
          turnstileLoader = null;
          reject(new Error('Turnstile API unavailable after script load'));
        }
      }

      function onError() {
        // Drop the failed tag so a retry requests the script again.
        script.remove();
        turnstileLoader = null;
        reject(new Error('Failed to load Turnstile script'));
      }

      script.addEventListener('load', onLoad, { once: true });
      script.addEventListener('error', onError, { once: true });

      if (!existing) {
        script.src = TURNSTILE_SRC;
        script.async = true;
        script.defer = true;
        document.head.appendChild(script);
      }
    });

    return turnstileLoader;
  }

  function linkFieldError(input, shown) {
    var errorId = input.getAttribute('data-error');
    if (!errorId) return;
    var current = (input.getAttribute('aria-describedby') || '')
      .split(/\s+/)
      .filter(function (id) {
        return id && id !== errorId;
      });
    if (shown) current.push(errorId);
    if (current.length > 0) {
      input.setAttribute('aria-describedby', current.join(' '));
    } else {
      input.removeAttribute('aria-describedby');
    }
  }

  var forms = Array.prototype.slice.call(document.querySelectorAll('[data-waitlist-form]'));
  forms.forEach(function (form) {
    var emailInput = form.querySelector('input[name="email"]');
    var crossPromoInput = form.querySelector('input[name="crossPromo"]');
    var submitBtn = form.querySelector('[data-waitlist-submit]');
    var submitLabel = form.querySelector('[data-waitlist-submit-label]');
    var turnstileSlot = form.querySelector('[data-turnstile-slot]');
    var statusEl = form.querySelector('[data-waitlist-status]');
    var emailErrorEl = emailInput ? document.getElementById(emailInput.getAttribute('data-error') || '') : null;

    if (!emailInput || !submitBtn || !statusEl) return;
    submitBtn.disabled = false;

    function attr(name) {
      return (form.getAttribute(name) || '').trim();
    }

    var endpoint = attr('data-endpoint');
    var product = attr('data-product');
    var lang = attr('data-lang');
    var source = attr('data-source');
    var rssUrl = attr('data-rss-url');
    var siteKey = attr('data-turnstile-site-key');

    var msg = {
      submit: attr('data-msg-submit'),
      submitting: attr('data-msg-submitting'),
      invalidEmail: attr('data-msg-invalid-email'),
      challengePending: attr('data-msg-challenge-pending'),
      challengeError: attr('data-msg-challenge-error'),
      unavailablePrefix: form.getAttribute('data-msg-unavailable-prefix') || '',
      unavailableLink: attr('data-msg-unavailable-link'),
      unavailableSuffix: attr('data-msg-unavailable-suffix'),
      success: attr('data-msg-success'),
      errorGeneric: attr('data-msg-error-generic'),
    };

    var turnstileToken = '';
    var turnstileWidgetId = null;
    var turnstileState = 'idle'; // idle | loading | ready | error
    var emailTouched = false;
    var submitting = false;

    function clearStatus() {
      statusEl.hidden = true;
      statusEl.removeAttribute('data-tone');
      statusEl.textContent = '';
    }

    function showStatus(tone, text) {
      statusEl.textContent = text;
      statusEl.setAttribute('data-tone', tone);
      statusEl.hidden = false;
    }

    function showUnavailableStatus() {
      statusEl.textContent = '';
      statusEl.appendChild(document.createTextNode(msg.unavailablePrefix));
      var link = document.createElement('a');
      link.href = rssUrl;
      link.textContent = msg.unavailableLink;
      statusEl.appendChild(link);
      statusEl.appendChild(document.createTextNode(msg.unavailableSuffix));
      statusEl.setAttribute('data-tone', 'info');
      statusEl.hidden = false;
    }

    function isValidEmail(raw) {
      var trimmed = raw.trim();
      if (!trimmed) return false;
      return emailInput.validity.valid && /^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(trimmed);
    }

    function syncEmailError(showError) {
      emailInput.setAttribute('aria-invalid', showError ? 'true' : 'false');
      linkFieldError(emailInput, showError);
      if (emailErrorEl) {
        emailErrorEl.textContent = msg.invalidEmail;
        emailErrorEl.hidden = !showError;
      }
    }

    function setSubmitting(next) {
      submitting = next;
      submitBtn.disabled = next;
      submitBtn.setAttribute('aria-busy', String(next));
      if (submitLabel) {
        submitLabel.textContent = next ? msg.submitting : msg.submit;
      }
    }

    function resetTurnstile() {
      turnstileToken = '';
      if (turnstileWidgetId !== null && window.turnstile && typeof window.turnstile.reset === 'function') {
        try {
          window.turnstile.reset(turnstileWidgetId);
        } catch (_err) {
          // Ignore reset errors if widget was unmounted.
        }
      }
    }

    function ensureTurnstile() {
      if (!siteKey || !turnstileSlot) return;
      if (turnstileState === 'loading' || turnstileState === 'ready') return;

      turnstileState = 'loading';
      turnstileSlot.hidden = false;

      loadTurnstileScript()
        .then(function (api) {
          if (turnstileWidgetId !== null) {
            turnstileState = 'ready';
            return;
          }
          var theme = document.documentElement.dataset.theme === 'dark' ? 'dark' : 'light';
          turnstileWidgetId = api.render(turnstileSlot, {
            sitekey: siteKey,
            language: lang,
            theme: theme,
            callback: function (token) {
              turnstileToken = token || '';
              turnstileState = 'ready';
              if (statusEl.getAttribute('data-tone') !== 'success') {
                clearStatus();
              }
            },
            'expired-callback': function () {
              turnstileToken = '';
            },
            'timeout-callback': function () {
              turnstileToken = '';
            },
            'error-callback': function () {
              turnstileToken = '';
              turnstileState = 'error';
              showStatus('error', msg.challengeError);
            },
          });
          turnstileState = 'ready';
        })
        .catch(function () {
          turnstileState = 'error';
          showStatus('error', msg.challengeError);
        });
    }

    // Lazy-load Turnstile only on first interaction with the form and only when configured.
    if (siteKey) {
      form.addEventListener('focusin', ensureTurnstile, { once: true });
      form.addEventListener('pointerdown', ensureTurnstile, { once: true });
    }

    emailInput.addEventListener('input', function () {
      emailTouched = true;
      if (emailInput.getAttribute('aria-invalid') === 'true' && isValidEmail(emailInput.value)) {
        syncEmailError(false);
      }
    });

    emailInput.addEventListener('blur', function () {
      if (!emailTouched && emailInput.value.trim() === '') return;
      syncEmailError(!isValidEmail(emailInput.value));
    });

    form.addEventListener('submit', function (event) {
      event.preventDefault();
      if (submitting) return;

      var email = emailInput.value.trim();
      if (!isValidEmail(email)) {
        emailTouched = true;
        syncEmailError(true);
        emailInput.focus();
        return;
      }

      syncEmailError(false);

      if (!siteKey) {
        showUnavailableStatus();
        return;
      }

      if (turnstileState === 'idle' || turnstileState === 'error') {
        if (turnstileWidgetId !== null) {
          resetTurnstile();
          turnstileState = 'ready';
        } else {
          ensureTurnstile();
        }
        showStatus('info', msg.challengePending);
        return;
      }

      if (!turnstileToken) {
        showStatus('info', msg.challengePending);
        return;
      }

      var payload = {
        email: email,
        product: product,
        lang: lang,
        crossPromo: Boolean(crossPromoInput && crossPromoInput.checked),
        source: source,
        turnstileToken: turnstileToken,
      };

      clearStatus();
      setSubmitting(true);

      var controller = typeof AbortController === 'function' ? new AbortController() : null;
      var timeoutId =
        controller && typeof setTimeout === 'function'
          ? setTimeout(function () {
              controller.abort();
            }, 15000)
          : null;

      fetch(endpoint, {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          Accept: 'application/json',
        },
        body: JSON.stringify(payload),
        signal: controller ? controller.signal : undefined,
      })
        .then(function (response) {
          return response
            .json()
            .catch(function () {
              return null;
            })
            .then(function (data) {
              return { status: response.status, ok: response.ok, data: data };
            });
        })
        .then(function (result) {
          if (result.ok) {
            showStatus('success', msg.success);
            emailInput.value = '';
            emailTouched = false;
            if (crossPromoInput) crossPromoInput.checked = false;
            resetTurnstile();
            return;
          }

          showStatus('error', msg.errorGeneric);
          resetTurnstile();
        })
        .catch(function () {
          showStatus('error', msg.errorGeneric);
          resetTurnstile();
        })
        .finally(function () {
          if (timeoutId !== null && typeof clearTimeout === 'function') clearTimeout(timeoutId);
          setSubmitting(false);
        });
    });
  });
})();
