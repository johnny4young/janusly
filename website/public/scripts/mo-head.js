(function (root) {
  root.classList.add('mo-js');
  window.setTimeout(function () {
    if (!root.dataset.moReady) root.classList.add('mo-safe');
  }, 2500);
})(document.documentElement);
