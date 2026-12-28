// What a tile shows when its item is copied: it rises over its neighbours and settles,
// while four corner brackets close in on it, hold and dry. Picked in an ABC test; the
// candidates that lost are in app-styles/kept. An item that was on the clipboard `already`
// gets the corners alone: nothing changed, so nothing moves.
//
// `box` is an empty box lying exactly over the tile, which the caller dries and removes.
// It moves along with the tile, so the corners stay on it. Returns what moves the two,
// for whoever has to stop it early.
'use strict';

const copyEffect = (() => {
  const LAND_MS = 200;
  const [HELD_MS, DOWN_MS] = [330, 620];

  function corners(box) {
    const line = `2px solid ${motion.ink()}`;
    for (const y of ['Top', 'Bottom']) {
      for (const x of ['Left', 'Right']) {
        const node = document.createElement('div');
        Object.assign(node.style, {
          position: 'absolute', boxSizing: 'border-box', width: '14px', height: '14px',
          [y.toLowerCase()]: '6px', [x.toLowerCase()]: '6px', [`border${y}`]: line, [`border${x}`]: line,
        });
        box.append(node);
        node.animate(
          { translate: [`${x === 'Left' ? -6 : 6}px ${y === 'Top' ? -6 : 6}px`, '0 0'], opacity: [0, 1] },
          { duration: LAND_MS, delay: motion.PRESS_MS / 2, easing: motion.LEAD, fill: 'backwards' });
      }
    }
  }

  // Grow away from the edges the tile lies against, or the window cuts off what grew.
  function growFrom(tile) {
    const [at, box] = [tile.parentElement.getBoundingClientRect(), tile.getBoundingClientRect()];
    const [left, right] = [box.left - at.left < 2, at.right - box.right < 6];
    const [top, bottom] = [box.top - at.top < 2, at.bottom - box.bottom < 2];
    return `${left === right ? 'center' : left ? 'left' : 'right'} ${top === bottom ? 'center' : top ? 'top' : 'bottom'}`;
  }

  function raise(tile, box) {
    const transformOrigin = growFrom(tile);
    const frames = (flat, up) => [
      { transformOrigin, scale: '1', ...flat, easing: motion.LEAD },
      { transformOrigin, scale: '1.04', ...up, offset: LAND_MS / DOWN_MS },
      { transformOrigin, scale: '1.04', ...up, offset: HELD_MS / DOWN_MS, easing: 'ease-in-out' },
      { transformOrigin, scale: '1', ...flat },
    ];
    return [
      tile.animate(frames(
        { zIndex: 1, boxShadow: '0 0 0 rgba(0, 0, 0, 0)' },
        { zIndex: 1, boxShadow: '0 7px 14px rgba(0, 0, 0, 0.7)' }), DOWN_MS),
      // The box carries only the corners, so it casts no shadow of its own.
      box.animate(frames(), DOWN_MS),
    ];
  }

  return (tile, box, already) => {
    corners(box);
    return already ? [] : raise(tile, box);
  };
})();
