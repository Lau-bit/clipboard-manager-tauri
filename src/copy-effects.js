// What a tile shows when its item is copied: four corner brackets close in on it, hold
// and dry, while the tile itself moves. How it moves is being picked in the ABC test
// (copy-abc.js); the corners won theirs and are the same in every candidate.
//
// `mark()` gives an empty box lying exactly over the tile, which the caller dries and
// removes. It moves along with the tile, so the corners stay on it.
'use strict';

const copyEffects = (() => {
  const LAND_MS = 200;
  // The corners' own time: they land with the press, hold, and are dry at the end.
  const [START_MS, HELD_MS, END_MS] = [
    motion.PRESS_MS / 2, motion.PRESS_MS / 2 + motion.DRY_MS * 0.35, motion.PRESS_MS / 2 + motion.DRY_MS];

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
          { duration: LAND_MS, delay: START_MS, easing: motion.LEAD, fill: 'backwards' });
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

  // Up over its neighbours, a moment there, and back down. `dip` presses it first.
  function raise(tile, box, { scale = 1.04, shadow = 14, held = 330, end = 620, dip = 0 }) {
    const always = { zIndex: 1, transformOrigin: growFrom(tile) };
    const flat = { ...always, scale: '1', boxShadow: '0 0 0 rgba(0, 0, 0, 0)' };
    const up = { ...always, scale: String(scale), boxShadow: `0 ${shadow / 2}px ${shadow}px rgba(0, 0, 0, 0.7)` };
    const frames = [
      { ...flat, offset: 0, easing: dip ? 'ease-out' : motion.LEAD },
      ...(dip ? [{ ...flat, scale: '0.96', offset: dip / end, easing: motion.LEAD }] : []),
      { ...up, offset: (dip + LAND_MS) / end },
      { ...up, offset: held / end, easing: 'ease-in-out' },
      { ...flat, offset: 1 },
    ];
    // The box carries only the corners, so it casts no shadow of its own.
    const bare = frames.map(({ boxShadow, zIndex, ...frame }) => frame);
    return [tile.animate(frames, end), box.animate(bare, end)];
  }

  // Comes up into its place from just below it.
  function rise(tile, box) {
    const timing = { duration: 280, easing: motion.LEAD };
    const frames = { transform: ['translateY(10px)', 'none'] };
    return [tile.animate({ ...frames, zIndex: [1, 1] }, timing), box.animate(frames, timing)];
  }

  const list = [
    { id: 'raise', name: 'Raise', move: (tile, box) => raise(tile, box, {}) },
    { id: 'high', name: 'Raise high', move: (tile, box) => raise(tile, box, { scale: 1.08, shadow: 24 }) },
    // Comes down as the corners dry.
    { id: 'stay', name: 'Stays up', move: (tile, box) => raise(tile, box, { held: HELD_MS, end: END_MS }) },
    { id: 'dip', name: 'Dip, raise', move: (tile, box) => raise(tile, box, { dip: 90, held: 400, end: 700 }) },
    { id: 'rise', name: 'Rise up', move: rise },
    { id: 'press', name: 'Round 2 E', move: tile => [motion.press(tile)] },
  ];

  let current = list[0];

  return {
    list,
    use: effect => { current = effect; },
    // Mark `tile` and move it. Returns what moves it, for whoever has to stop it early.
    play(tile, mark, effect = current) {
      const box = mark();
      corners(box);
      return effect.move(tile, box);
    },
  };
})();
