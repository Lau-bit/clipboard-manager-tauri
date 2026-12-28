// Motion in the history grid (⚙ → Animations): copying an item presses its tile
// and marks it (copy-effects.js), and a new item inks in while the others make room.
// The feel and the switches are animations.js's. Everything is element.animate(),
// so nothing is left behind and the resting look is styles.css's alone.
'use strict';

const tileMotion = (() => {
  const SLIDE_MS = 220;
  let live = false;
  let sliding = [];
  let marks = [];
  let moves = [];
  const resting = new WeakMap(); // tile -> its place on screen when nothing moves

  const grid = () => document.getElementById('history-grid');
  const tileOf = id => [...grid().children].find(node => node.dataset.itemId === id);
  const seen = node => !!node?.offsetParent && !document.body.classList.contains('items-covered');

  // Drawn over the tile, never inside it: updateHistoryNode owns what is in there.
  // Under #items-cover (z-index 3), so nothing shows through the privacy cover.
  function overlay(tile, styles) {
    const host = grid().parentElement;
    const [at, box] = [host.getBoundingClientRect(), resting.get(tile)];
    const node = document.createElement('div');
    node.setAttribute('aria-hidden', 'true');
    Object.assign(node.style, {
      position: 'absolute', zIndex: 1, pointerEvents: 'none', boxSizing: 'border-box',
      left: `${box.left - at.left - host.clientLeft}px`, top: `${box.top - at.top - host.clientTop}px`,
      width: `${box.width}px`, height: `${box.height}px`,
    }, styles);
    host.append(node);
    marks.push(node);
    return node;
  }
  function clearMarks() {
    marks.forEach(node => node.remove());
    marks = [];
    // Back to its size at once: the next thing to happen measures the tiles.
    moves.forEach(animation => animation.cancel());
    moves = [];
  }
  const dry = (node, delay) => {
    node.animate([
      { offset: 0, opacity: 1 }, { offset: 0.35, opacity: 1, easing: 'ease-in-out' }, { offset: 1, opacity: 0 },
    ], { duration: motion.DRY_MS, delay, fill: 'both' }).onfinish = () => node.remove();
  };

  // Run `render`, and let every tile it moved glide from where it was seen.
  function slide(render) {
    const scrolled = grid().scrollTop > 0;
    const from = new Map([...grid().children].map(node => [node, node.getBoundingClientRect()]));
    render();
    sliding.forEach(animation => animation.cancel());
    sliding = [];
    for (const node of grid().children) {
      const was = from.get(node);
      const now = node.getBoundingClientRect();
      resting.set(node, now);
      // Back from further down the page: everything moved, so nothing usefully glides.
      if (!was || scrolled) continue;
      const [dx, dy] = [was.left - now.left, was.top - now.top];
      if (Math.abs(dx) < 1 && Math.abs(dy) < 1) continue;
      // To the top of the next column: across the whole grid is a long way to fly.
      const frames = Math.abs(dx) < 1 ? { translate: [`0 ${dy}px`, '0 0'] } : { opacity: [0, 1] };
      sliding.push(node.animate(frames, { duration: SLIDE_MS, easing: motion.LEAD }));
    }
  }

  // A new item. One copied before only moves back to the front.
  function arrive(id, render) {
    if (!live || !motion.isOn('arrive') || !seen(grid())) return render();
    const known = !!tileOf(id);
    clearMarks();
    slide(render);
    const tile = tileOf(id);
    if (known || !seen(tile)) return;
    tile.animate({ opacity: [0, 1], scale: ['1.04', '1'] },
      { duration: motion.PRESS_MS, easing: 'cubic-bezier(0.5, 0, 0.9, 0.5)' });
    dry(overlay(tile, { border: `1px solid ${motion.ink()}` }), 0);
  }

  // The user copied an item. False when there was no tile to show it on, and the
  // caller says it in words instead.
  function copied(id, render) {
    if (!motion.isOn('copy') || !seen(grid())) { render(); return false; }
    clearMarks();
    slide(render);
    const tile = tileOf(id);
    if (!seen(tile)) return false;
    mark(tile);
    return true;
  }

  function mark(tile) {
    moves = copyEffects.play(tile, () => {
      const box = overlay(tile);
      dry(box, motion.PRESS_MS / 2);
      return box;
    });
  }

  // The chosen effect on the newest item, with nothing copied (copy-abc.js).
  function preview() {
    const tile = grid().firstElementChild;
    if (!seen(tile)) return;
    clearMarks();
    grid().scrollTop = 0;
    resting.set(tile, tile.getBoundingClientRect());
    mark(tile);
  }

  // The marks do not scroll with the tiles, so they go when the user scrolls.
  document.addEventListener('wheel', clearMarks, { passive: true });

  // What is on the clipboard already when the app opens is not news.
  return { arrive, copied, preview, dry, start: () => { live = true; } };
})();
