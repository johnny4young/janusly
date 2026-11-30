(function (root) {
  root.classList.add('m-enter');
  window.setTimeout(function () {
    root.classList.add('m-enter-done');
  }, 700);
})(document.documentElement);
