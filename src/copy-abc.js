// The running ABC test: how the tile moves when copied. Temporary; app-styles/README.md,
// "ABC tests", says how it ends.
'use strict';

{
  for (const old of ['abc:copy', 'abc:copy-2', 'clipboard:copyEffect', 'clipboard:copyCompareHidden']) localStorage.removeItem(old);

  abcTest({
    id: 'copy-3',
    title: 'Copy effect, round 3',
    options: copyEffects.list,
    use: copyEffects.use,
    // Room around the sample tile to rise in, and enough of it for all four corners.
    card: { width: 72, height: 60 },
    sample(tile, view, effect) {
      while (tile.nextSibling) tile.nextSibling.remove();
      tile.getAnimations().forEach(animation => animation.cancel());
      tile.style.inset = '6px 5px';
      copyEffects.play(tile, () => {
        const node = document.createElement('div');
        Object.assign(node.style, { position: 'absolute', inset: '6px 5px', zIndex: 1 });
        view.append(node);
        tileMotion.dry(node, motion.PRESS_MS / 2);
        return node;
      }, effect);
    },
    tryOut: () => tileMotion.preview(),
    atStart: true,
    shrink: '#workspace',
    reopen: document.getElementById('animation-menu'),
    reopenClass: 'settings-action',
  });
}
