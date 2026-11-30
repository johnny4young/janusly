(function () {
  var links = Array.prototype.slice.call(document.querySelectorAll('.nav__links .nav__link[href^="#"]'));
  if (links.length) {
    var sections = links
      .map(function (link) {
        var id = link.getAttribute('href').slice(1);
        var target = document.getElementById(id);
        return target ? { id: id, link: link, target: target } : null;
      })
      .filter(Boolean);

    function setActive(activeId) {
      sections.forEach(function (entry) {
        var on = entry.id === activeId;
        entry.link.classList.toggle('is-active', on);
        if (on) entry.link.setAttribute('aria-current', 'location');
        else entry.link.removeAttribute('aria-current');
      });
    }

    function update() {
      var scrollPos = window.scrollY + 140;
      var active = '';
      for (var i = 0; i < sections.length; i++) {
        var top = sections[i].target.getBoundingClientRect().top + window.scrollY;
        if (scrollPos >= top) active = sections[i].id;
      }
      setActive(active);
    }

    var ticking = false;
    window.addEventListener(
      'scroll',
      function () {
        if (ticking) return;
        ticking = true;
        window.requestAnimationFrame(function () {
          update();
          ticking = false;
        });
      },
      { passive: true },
    );

    links.forEach(function (link) {
      link.addEventListener('click', function () {
        var id = link.getAttribute('href').slice(1);
        setActive(id);
      });
    });

    update();
  }

  var toggle = document.querySelector('.nav__toggle');
  if (toggle && typeof MutationObserver === 'function') {
    var syncToggleLabel = function () {
      var expanded = toggle.getAttribute('aria-expanded') === 'true';
      var nextLabel = expanded
        ? toggle.getAttribute('data-close-label')
        : toggle.getAttribute('data-open-label');
      if (nextLabel) toggle.setAttribute('aria-label', nextLabel);
    };
    new MutationObserver(syncToggleLabel).observe(toggle, {
      attributes: true,
      attributeFilter: ['aria-expanded'],
    });
  }

  var isEs = (document.documentElement.lang || '').toLowerCase().indexOf('es') === 0;
  if (isEs && typeof MutationObserver === 'function') {
    var translatePause = function () {
      document.querySelectorAll('.loop-pause').forEach(function (btn) {
        var paused = btn.classList.contains('is-paused');
        var label = paused ? 'Reproducir animación' : 'Pausar animación';
        if (btn.getAttribute('aria-label') !== label) {
          btn.setAttribute('aria-label', label);
          btn.title = label;
        }
      });
    };
    translatePause();
    new MutationObserver(translatePause).observe(document.body, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ['class'],
    });
  }
})();
