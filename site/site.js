// How loud the sample clip is, 20 values a second, 0 to 99
const LOUD = [7,8,7,6,6,6,6,6,93,88,72,65,51,47,41,42,40,31,29,26,48,44,41,43,37,32,33,26,26,67,46,43,33,29,19,16,14,13,12,11,9,9,73,74,62,62,64,52,50,48,40,41,41,38,34,33,30,28,29,27,24,23,22,21,20,18,19,17,17,16,17,14,14,12,13,13,11,12,12,10,10,11,10,10,11,9,9,9,10,11,10,9,10,10,11,9,9,9,8,67,78,62,62,68,58,59,55,55,56,49,51,42,40,42,44,39,37,40,39,35,35,35,38,37,32,28,28,29,28,27,31,25,29,24,23,21,23,20,20,22,20,21,21,90,97,86,67,66,65,59,56,57,58,50,99,94,80,77,69,71,67,56,51,54,50,46,43,42,36,36,36,39,31,34,32,31,28,30,27,28,23,24,22,22,20,20,19,18,19,21,17,17,16,78,86,69,67,80,56,59,59,59,52,54,48,48,42,46,41,38,35,37,33,32,30,32,28,25,27,25,25,22,18,19,18,20,17,18,17,16,15,14,13,15,13,14,12,12,12,11,11,10,10,10,10,9,9,9,8,9,8,8,9,8,51,52,51,49,46,40,40,35,38,33,33,30,28,29,27,26,26,23,24,22,72,48,43,32,25,22,18,15,16,16,17,16,17,15,15,15,14,14,13,14,14,12,14,12,13,13,12,13,13,13,13,12,14,12,11,13,13,13,75,68,81,68,72,64,55,57];
const LENGTH = 16; // of the sample clip, in seconds
const SHORTEST = 0.5;
const PICTURES = 32; // side by side in canyon-run-film.webp, one for every half second
const LAST = LENGTH - 0.06; // a clip that reaches its very end shows its first picture again

const player = document.getElementById('player');
const find = (selector) => player.querySelector(selector);
const video = find('video');
const strip = find('.strip');
const canvas = find('canvas');
const button = find('.cut');
const [from, to] = [find('.grip.start'), find('.grip.end')];
const calm = matchMedia('(prefers-reduced-motion: reduce)');
const film = new Image();

let start = 4;
let end = 10;
let at = start;
let cut = false;
let marking = false; // T was pressed once
let wanted = false; // whether it should play
let chosen = false; // the visitor started or stopped it, so it no longer starts by itself
let held = null; // the pointer that drags something
let zoom = null; // the strip on its way between the whole clip and the kept part

const clamp = (value, low, high) => Math.min(Math.max(value, low), high);
const time = (seconds, digits) => {
  const minutes = Math.floor(seconds / 60);
  return `${minutes}:${(seconds - minutes * 60).toFixed(digits).padStart(digits ? 3 + digits : 2, '0')}`;
};
// every digit in a box of its own, so that nothing moves while they change
const figures = (element, text) => {
  if (element.textContent === text) return;
  element.replaceChildren(...[...text].map((letter) => {
    if (!/\d/.test(letter)) return letter;
    const digit = document.createElement('i');
    digit.textContent = letter;
    return digit;
  }));
};

// What is seen

// all of the clip, or what was kept of it
const shown = () => (cut ? [start, end] : [0, LENGTH]);

function show() {
  const [first, last] = shown();
  const part = (t) => ((t - first) / (last - first)).toFixed(5);
  player.style.setProperty('--p', clamp(part(at), 0, 1));
  figures(find('.now'), time(Math.max(at - first, 0), 1));
  if (cut) return;
  player.style.setProperty('--a', part(start));
  player.style.setProperty('--b', part(end));
  figures(find('.from'), time(start, 3));
  figures(find('.to'), time(end, 3));
  figures(find('.long'), `${(end - start).toFixed(1)}\u00a0s`);
  for (const [grip, t, low, high] of [[from, start, 0, end - SHORTEST], [to, end, start + SHORTEST, LENGTH]]) {
    const values = { 'aria-valuemin': low.toFixed(1), 'aria-valuemax': high.toFixed(1), 'aria-valuenow': t.toFixed(1), 'aria-valuetext': time(t, 3) };
    for (const [name, value] of Object.entries(values)) if (grip.getAttribute(name) !== value) grip.setAttribute(name, value);
  }
}

function draw() {
  const scale = devicePixelRatio || 1;
  const [width, height] = [canvas.clientWidth, canvas.clientHeight];
  if (!width) return;
  canvas.width = Math.round(width * scale);
  canvas.height = Math.round(height * scale);
  const g = canvas.getContext('2d');
  g.scale(scale, scale);
  const [first, last] = zoom ? [0, LENGTH] : shown();
  const when = (x) => first + (x / width) * (last - first);
  if (film.naturalWidth) {
    const [w, h] = [film.naturalWidth / PICTURES, film.naturalHeight];
    const wide = (height * w) / h;
    for (let x = 0; x < width; x += wide) {
      const picture = clamp(Math.round(when(x + wide / 2) * 2), 0, PICTURES - 1);
      g.drawImage(film, picture * w, 0, w, h, x, 0, wide + 0.5, height);
    }
  }
  g.fillStyle = getComputedStyle(player).color;
  g.beginPath();
  g.moveTo(0, height);
  for (let x = 0; x <= width; x++) {
    const loud = LOUD[clamp(Math.floor(when(x) * 20), 0, LOUD.length - 1)];
    g.lineTo(x, height - 2 - (loud / 99) * height * 0.46);
  }
  g.lineTo(width, height);
  g.fill();
}

// Playing

// One seek at a time, and always to the newest place
let next = null;
let before = at; // where it played a moment ago
function seek(t) {
  load();
  at = before = clamp(t, 0, LENGTH);
  show();
  if (video.seeking) next = at;
  else {
    next = null;
    video.currentTime = Math.min(at, LAST);
  }
}
video.addEventListener('seeked', () => {
  if (next === null) return;
  video.currentTime = Math.min(next, LAST);
  next = null;
});

// It goes back to the start where the kept part ends. Whoever went past that end, or before the start, hears it from there
let frame = 0;
function tick() {
  frame = 0;
  if (video.paused) return;
  if (!video.seeking) {
    const now = video.currentTime;
    const stop = Math.min(end, LAST);
    const over = (before < stop && now >= stop) || now < before - 1;
    before = now;
    if (over) seek(start);
    else { at = now; show(); }
  }
  frame = requestAnimationFrame(tick);
}
video.addEventListener('play', () => {
  player.classList.add('playing');
  find('.play').setAttribute('aria-label', 'Pause');
  frame ||= requestAnimationFrame(tick);
});
video.addEventListener('pause', () => {
  player.classList.remove('playing');
  find('.play').setAttribute('aria-label', 'Play');
});

// Any moment of the clip has to be there at once. A host that only sends whole files (Cloudflare Pages is one) sends it
// once, and it is kept here. Every other one is asked for the parts by the browser itself
const address = video.getAttribute('src');
video.removeAttribute('src');
video.load();
let loading = null;
let loaded = false;
let inSight = false;
async function whole(answer) {
  video.src = URL.createObjectURL(await answer.blob());
  video.currentTime = Math.min(at, LAST);
}
function load() {
  loading ??= (async () => {
    try {
      const answer = await fetch(address, { headers: { Range: 'bytes=0-1' } });
      if (answer.status === 200) {
        await whole(answer);
        return;
      }
    } catch {
      // opened as a file, for example: the browser can still read it
    }
    video.preload = 'auto';
    video.src = address;
    video.currentTime = Math.min(at, LAST);
    // the browser may have answered from what it had kept of an earlier visit
    video.addEventListener('loadedmetadata', async () => {
      if (video.seekable.length && video.seekable.end(0) > LENGTH - 1) return;
      const answer = await fetch(address).catch(() => null);
      if (!answer?.ok) return;
      await whole(answer);
      if (wanted && inSight) play();
    }, { once: true });
  })().finally(() => {
    loaded = true;
    if (wanted && inSight) play();
  });
}

function play() {
  load();
  if (!loaded) return;
  if (Math.abs(at - end) < 0.1 || at >= LAST || (cut && at < start)) seek(start);
  video.play().catch(() => {});
}
function toggle() {
  chosen = true;
  wanted = video.paused;
  if (wanted) play();
  else video.pause();
}
find('.play').addEventListener('click', toggle);

// By itself only where it can be seen, and only for those who don't mind motion or its size
if (!navigator.connection?.saveData) load();
new IntersectionObserver(([entry]) => {
  inSight = entry.isIntersecting;
  if (!inSight) return video.pause();
  if (!chosen && !calm.matches && !navigator.connection?.saveData) wanted = true;
  if (wanted) play();
}, { threshold: 0.4 }).observe(player);

// Trimming

function move(edge, t) {
  marking = false;
  if (edge === 'start') start = clamp(t, 0, end - SHORTEST);
  else end = clamp(t, start + SHORTEST, LENGTH);
  seek(edge === 'start' ? start : end);
}

// A handle follows the pointer, and the picture shows the frame under it. Anywhere else on the strip, the pointer seeks
strip.addEventListener('pointerdown', (event) => {
  if (event.button || held !== null) return;
  held = event.pointerId;
  strip.setPointerCapture(held);
  video.pause();
  const edge = event.target === from ? 'start' : event.target === to ? 'end' : null;
  const box = strip.getBoundingClientRect();
  const [first, last] = shown();
  const under = (e) => first + ((e.clientX - box.left) / box.width) * (last - first);
  const off = edge ? under(event) - (edge === 'start' ? start : end) : 0;
  const drag = new AbortController();
  const go = (e) => {
    if (e.pointerId !== held) return;
    const t = clamp(under(e) - off, first, last);
    if (edge) move(edge, t);
    else seek(t);
  };
  const done = (e) => {
    if (e.pointerId !== held) return;
    drag.abort();
    held = null;
    if (!wanted) return;
    // what comes before an end is what tells whether it is right
    if (edge === 'end') seek(Math.max(start, end - 1.5));
    play();
  };
  if (!edge) go(event);
  strip.addEventListener('pointermove', go, { signal: drag.signal });
  for (const type of ['pointerup', 'pointercancel']) strip.addEventListener(type, done, { signal: drag.signal });
});

for (const [grip, edge] of [[from, 'start'], [to, 'end']]) {
  grip.addEventListener('keydown', (event) => {
    const now = edge === 'start' ? start : end;
    const step = event.shiftKey ? 1 : 0.1;
    const t = { ArrowLeft: now - step, ArrowDown: now - step, ArrowRight: now + step, ArrowUp: now + step, PageDown: now - 1, PageUp: now + 1, Home: 0, End: LENGTH }[event.key];
    if (t === undefined) return;
    event.preventDefault();
    chosen = true;
    wanted = false;
    video.pause();
    move(edge, t);
  });
}

// T sets the start, and T again the end
function mark() {
  if (cut) return;
  if (marking && at >= start + SHORTEST) {
    end = at;
    marking = false;
    if (wanted) seek(start);
  } else {
    start = Math.min(at, LENGTH - SHORTEST);
    end = LENGTH;
    marking = true;
  }
  show();
}

// The kept part grows until it fills the strip, or goes back to its place. Pressed on the way, it turns round
function cutOrUndo() {
  if (held !== null) return;
  if (!cut && [from, to].includes(document.activeElement)) button.focus({ preventScroll: true });
  cut = !cut;
  marking = false;
  player.classList.toggle('is-cut', cut);
  for (const grip of [from, to]) grip.tabIndex = cut ? -1 : 0;
  button.textContent = cut ? 'Undo' : 'Cut';
  find('.said').textContent = cut ? `Cut to ${(end - start).toFixed(1)} seconds` : 'Cut undone';
  if (zoom) zoom.reverse();
  else {
    const look = getComputedStyle(player);
    const times = LENGTH / (end - start);
    zoom = canvas.animate(
      [{ transform: 'none' }, { transform: `translateX(${(-start / LENGTH) * times * 100}%) scaleX(${times})` }],
      { duration: calm.matches ? 0 : parseFloat(look.getPropertyValue('--slow')), easing: look.getPropertyValue('--ease-move'), direction: cut ? 'normal' : 'reverse', fill: 'both' },
    );
    zoom.onfinish = () => {
      zoom.cancel();
      zoom = null;
      player.classList.remove('is-moving');
      draw();
      show();
    };
    player.classList.add('is-moving');
    draw();
  }
  seek(start);
  if (wanted) play();
}
button.addEventListener('click', cutOrUndo);

// The player's own keys. A click on it gives it the focus, not the button under the pointer, so that they work after it.
// T and Enter also work while the pointer rests on it; Space then still scrolls the page
let over = false;
player.addEventListener('pointerenter', (event) => { over = event.pointerType === 'mouse'; });
player.addEventListener('pointerleave', () => { over = false; });
player.addEventListener('mousedown', (event) => {
  event.preventDefault();
  player.focus({ preventScroll: true });
});
addEventListener('keydown', (event) => {
  if (event.ctrlKey || event.metaKey || event.altKey) return;
  const inside = player.contains(document.activeElement);
  if (!inside && !over) return;
  const other = document.activeElement?.matches('a, button:not(.grip)');
  const key = event.key.toLowerCase();
  const space = key === ' ' && inside && !other;
  if (space) event.preventDefault();
  if (event.repeat || held !== null) return;
  if (space) toggle();
  else if (key === 't') mark();
  else if (key === 'enter' && !other) {
    event.preventDefault();
    cutOrUndo();
  }
});

// At first the frame closes in on the good part, unless someone takes hold of it

const [firstStart, firstEnd] = [start, end];
let closing = 0;
const settle = () => {
  if (!closing) return;
  cancelAnimationFrame(closing);
  closing = 0;
  [start, end] = [firstStart, firstEnd];
  show();
};
player.addEventListener('pointerdown', settle, true);
addEventListener('keydown', settle, true);
if (!calm.matches) {
  const begun = performance.now();
  const step = (now) => {
    const done = clamp((now - begun) / 700, 0, 1);
    const eased = 1 - (1 - done) ** 4;
    start = firstStart * eased;
    end = LENGTH - (LENGTH - firstEnd) * eased;
    show();
    closing = done < 1 ? requestAnimationFrame(step) : 0;
  };
  closing = requestAnimationFrame(step);
}

film.addEventListener('load', draw);
film.src = 'media/canyon-run-film.webp';
new ResizeObserver(draw).observe(strip);
// a window that moves to a sharper screen keeps its size
(function sharpen() {
  matchMedia(`(resolution: ${devicePixelRatio}dppx)`).addEventListener('change', () => { draw(); sharpen(); }, { once: true });
})();
player.classList.add('ready');
draw();
show();

// Looking through the clip on the page: 24 pictures of its 16 seconds in skim-film.webp, four to a row
{
  const clip = document.querySelector('.skim .shot');
  const [frames, line] = ['.frames', '.line'].map((part) => clip.querySelector(part));
  const pictures = new Image();
  let place = 0.4; // from 0 to 1
  let down = null; // where a finger touched it, until it goes sideways: it may only be scrolling the page

  const look = (to) => {
    place = clamp(to, 0, 0.999);
    const picture = Math.floor(place * 24);
    const seconds = Math.floor(place * LENGTH);
    frames.style.backgroundPosition = `${(picture % 4) / 3 * 100}% ${Math.floor(picture / 4) / 5 * 100}%`;
    clip.style.setProperty('--at', `${place * 100}%`);
    line.dataset.time = time(seconds, 0);
    clip.setAttribute('aria-valuenow', seconds);
    clip.setAttribute('aria-valuetext', line.dataset.time);
  };
  const follow = (event) => {
    const { left, width } = clip.getBoundingClientRect();
    look((event.clientX - left) / width);
  };

  pictures.onload = () => {
    frames.style.backgroundImage = `url("${pictures.src}")`;
    for (const [name, value] of Object.entries({ role: 'slider', tabindex: 0, 'aria-label': 'Look through the clip', 'aria-valuemin': 0, 'aria-valuemax': LENGTH - 1 })) clip.setAttribute(name, value);
    look(place);
    clip.classList.add('ready');
    clip.addEventListener('click', follow);
    clip.addEventListener('pointerdown', (event) => { down = event.pointerType === 'touch' ? event.clientX : null; });
    clip.addEventListener('pointermove', (event) => {
      if (down !== null && Math.abs(event.clientX - down) < 8) return;
      down = null;
      follow(event);
    });
    clip.addEventListener('keydown', (event) => {
      const step = { ArrowLeft: -1, ArrowDown: -1, ArrowRight: 1, ArrowUp: 1 }[event.key];
      if (!step || event.ctrlKey || event.altKey || event.metaKey) return;
      event.preventDefault();
      look((Math.floor(place * 24) + step + 0.5) / 24);
    });
  };
  new IntersectionObserver(([seen], observer) => {
    if (!seen.isIntersecting) return;
    observer.disconnect();
    pictures.src = 'media/skim-film.webp';
  }, { rootMargin: '400px' }).observe(clip);
}
