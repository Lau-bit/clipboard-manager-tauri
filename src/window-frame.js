// Windows draws a 1px outline round a window even with its title bar off. Painting it the
// page's own background removes the seam between apps sitting edge to edge, as in Localhost
// Cockpit and Agent Deck. Follows theme switches. The same file in every app with the
// setting: edit them together.
(() => {
  let hidden = null; // unknown until settings load; Rust has painted the startup colour
  let sent;
  const canvas = document.createElement('canvas');
  canvas.width = canvas.height = 1;
  const ctx = canvas.getContext('2d', { willReadFrequently: true });

  // Through a canvas, so any CSS colour syntax a theme uses comes out as #rrggbb.
  function pageColour() {
    ctx.fillStyle = getComputedStyle(document.body).backgroundColor;
    ctx.fillRect(0, 0, 1, 1);
    const [r, g, b] = ctx.getImageData(0, 0, 1, 1).data;
    return '#' + [r, g, b].map(v => v.toString(16).padStart(2, '0')).join('');
  }

  function paint() {
    const invoke = window.__TAURI__?.core?.invoke;
    if (hidden === null || !invoke) return;
    const colour = hidden ? pageColour() : null;
    if (colour === sent) return;
    sent = colour;
    invoke('set_window_frame', { colour }).catch(error => {
      sent = undefined;
      console.error('set_window_frame failed', error);
    });
  }

  // Themes write onto <html>; view modes are classes on <body>.
  const watch = new MutationObserver(paint);
  watch.observe(document.documentElement, { attributes: true });
  watch.observe(document.body, { attributes: true });

  window.windowFrame = {
    set(next) {
      hidden = !!next;
      paint();
    },
  };
})();
