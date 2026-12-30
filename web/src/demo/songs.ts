// A cover for each invented song.

import { range, svg } from './svg';

const stars = (count: number, colour = '#fff') =>
  range(count).map((n) =>
    `<circle cx="${(n * n * 53 + n * 131 + 23) % 300}" cy="${(n * n * 29 + n * 71 + 17) % 190}" r="${1 + (n % 3) * 0.7}" fill="${colour}"/>`).join('');

const sky = (id: string, ...colours: string[]) =>
  `<defs><linearGradient id="${id}" x2="0" y2="1">${colours.map((colour, n) =>
    `<stop offset="${n / (colours.length - 1)}" stop-color="${colour}"/>`).join('')}</linearGradient></defs>` +
  `<rect width="300" height="300" fill="url(#${id})"/>`;

const note = (x: number, y: number, size: number, colour: string) =>
  `<g transform="translate(${x} ${y}) scale(${size})" fill="${colour}"><ellipse cx="0" cy="30" rx="9" ry="7" transform="rotate(-18 0 30)"/>` +
  '<path d="M5 28V-8c4 10 18 10 16 26-3-9-9-10-12-11v21z"/></g>';

/** The moon has come apart, and the music goes on. */
export const segfaultSerenade = svg(
  sky('a', '#1b1446', '#6a2c7c', '#e0607e') + stars(22) +
    '<path d="M150 34a72 72 0 0 0-10 143l14-34-20-18 22-28-14-20z" fill="#ffe2a0"/>' +
    '<path d="M164 40a72 72 0 0 1 4 144l12-36-20-18 22-28-16-22z" fill="#ffd27a" transform="translate(12 8) rotate(6 170 110)"/>' +
    note(52, 96, 1.1, '#fff') + note(250, 58, 0.8, '#ffd27a') + note(262, 150, 1, '#fff') +
    '<path d="M0 226q70-46 150-14t150-20v108H0z" fill="#3a1c5c"/><path d="M0 254q90-30 170-6t130-12v64H0z" fill="#24123f"/>',
);

/** A boot in the snow. */
export const coldBootMorning = svg(
  sky('a', '#8fc3dd', '#dcecf0', '#ffe3c7') + '<circle cx="222" cy="112" r="34" fill="#fff4d6"/>' +
    '<path d="M0 206q80-34 160-10t140-14v118H0z" fill="#fff"/>' +
    '<path d="M98 70h72v98c4 18 56 14 62 44v22H98z" fill="#a4502f"/><path d="M92 228h144v18H92z" fill="#4b2a20"/>' +
    '<path d="M90 60h88v24q-10 10-20 0t-22 2-22 0-24-2z" fill="#fff"/>' +
    '<path d="M128 112h30M128 134h30M130 156h30" stroke="#ffd9a0" stroke-width="6" stroke-linecap="round"/>' +
    '<path d="M170 176q40 4 56 24-26-10-56-10z" fill="#fff"/><path d="M0 250q80-20 150-4t150-8v62H0z" fill="#eaf4f8"/>' +
    range(16).map((n) => `<circle cx="${(n * 83 + 12) % 300}" cy="${(n * 47 + 9) % 220}" r="${2.5 + (n % 3)}" fill="#fff"/>`).join(''),
);

/** A bedtime book with a page missing. */
export const pageFaultLullaby = svg(
  sky('a', '#0f1a3c', '#27407a') + stars(18, '#ffe9a8') +
    '<path d="M196 34a46 46 0 1 0 40 70 38 38 0 1 1-40-70z" fill="#ffe9a8"/>' +
    '<path d="M150 254q-60-34-120-14V130q60-20 120 14z" fill="#f7efdc"/><path d="M150 254q60-34 120-14V130q-60-20-120 14z" fill="#e8dcc0"/>' +
    '<path d="M50 156q40-8 80 10M50 178q40-8 80 10M50 200q40-8 80 10" fill="none" stroke="#a99b7c" stroke-width="5" stroke-linecap="round"/>' +
    '<path d="M172 146q44-18 82-8v82q-38-8-82 10l8-16-10-12 10-16-8-12 8-14z" fill="#27407a"/>' +
    '<path d="M196 96l34-22 18 34-34 20z" fill="#f7efdc" transform="rotate(14 220 100)"/>',
);

/** Two birds, and the cage they came from. */
export const freeMeTwice = svg(
  '<rect width="300" height="300" fill="#f4b942"/><circle cx="150" cy="150" r="120" fill="#f8cc6b"/>' +
    '<g fill="none" stroke="#5a2d1a" stroke-width="7"><path d="M52 262V172a52 52 0 0 1 104 0v90z"/><path d="M104 120v142M78 128v134M130 128v134"/><circle cx="104" cy="110" r="9"/></g>' +
    '<path d="M44 258h120v14H44z" fill="#5a2d1a"/><path d="M156 180l44-14v84l-44 12z" fill="#f8cc6b" stroke="#5a2d1a" stroke-width="7"/>' +
    '<path d="M196 122q-26-40-54-34 22 8 28 34-14 12-34 10 38 24 72 2l18-12-14-8q-6-4-16 8z" fill="#c23b4a"/>' +
    '<path d="M256 62q-20-32-44-28 18 8 22 28-12 10-28 8 32 20 60 2l14-10-12-6q-6-4-12 6z" fill="#2f6f8f"/>',
);

/** A wave, measured. */
export const fortyEight = svg(
  '<rect width="300" height="300" fill="#10233a"/><path d="M0 150h300" stroke="#2f4d70" stroke-width="3"/>' +
    range(19).map((n) => {
      const x = 15 + n * 15;
      const y = Math.round(150 - 92 * Math.sin((x / 300) * Math.PI * 3));
      return `<path d="M${x} 150V${y}" stroke="#4fc3b0" stroke-width="4"/><circle cx="${x}" cy="${y}" r="6.5" fill="#ffcf5c"/>`;
    }).join(''),
);

/** A ring of buffers: some full, some not, and two hands that chase each other. */
export const roundTheRing = svg(
  '<rect width="300" height="300" fill="#f3e4cf"/>' +
    range(12).map((n) =>
      `<path d="M150 40a110 110 0 0 1 52 13l-24 45a59 59 0 0 0-28-7z" transform="rotate(${n * 30} 150 150)" fill="${n < 7 ? ['#e4572e', '#f08a4b', '#f3a712'][n % 3] : '#d9c3a3'}"/>`).join('') +
    '<path d="M150 150V84" stroke="#29335c" stroke-width="10" stroke-linecap="round"/><path d="M150 150l-42 46" stroke="#29335c" stroke-width="10" stroke-linecap="round"/><circle cx="150" cy="150" r="14" fill="#29335c"/>',
);

/** The last drop, and an empty glass. */
export const underrunBlues = svg(
  sky('a', '#1d3f72', '#3d79b8') +
    '<path d="M0 46h136q40 0 40 40v22h-38V92q0-8-8-8H0z" fill="#c9d8e6"/><path d="M74 20h46v26H74zM60 10h74v14H60z" fill="#9fb6cb"/>' +
    '<path d="M157 128q-15 22-15 33a15 15 0 0 0 30 0q0-11-15-33z" fill="#bfe6ff"/>' +
    '<path d="M104 190h106l-14 88h-78z" fill="#fff" opacity=".22"/><path d="M104 190l14 88h78l14-88" fill="none" stroke="#fff" stroke-width="7" stroke-linejoin="round"/>' +
    '<path d="M116 268h82l-2 10h-78z" fill="#bfe6ff"/>',
);

/** All is well here. Not so much behind it. */
export const worksOnMyMachine = svg(
  '<rect width="300" height="300" fill="#3b1420"/>' +
    '<path d="M22 236q-8-70 34-104 0 34 16 40 0-74 58-118-6 50 26 74 6-30 28-44-2 46 26 60 10-16 8-36 56 50 44 128z" fill="#f2632c"/>' +
    '<path d="M62 236q-2-48 28-68 4 22 16 26 4-46 40-70 0 34 26 46 12 6 14-14 38 34 34 80z" fill="#ffc53d"/>' +
    '<rect x="66" y="126" width="168" height="114" rx="9" fill="#262b33"/><rect x="77" y="137" width="146" height="92" fill="#e9f5ec"/>' +
    '<path d="M118 184l24 24 42-48" fill="none" stroke="#2f9e5b" stroke-width="15" stroke-linecap="round" stroke-linejoin="round"/><path d="M40 240h220l-12 20H52z" fill="#8d97a5"/>',
);

/** Two halves that do not agree. */
export const mergeConflict = svg(
  '<path d="M0 0h150v300H0z" fill="#ffd9d2"/><path d="M150 0h150v300H150z" fill="#cfe3f5"/>' +
    '<path d="M138 104c-20-46-104-44-104 22 0 54 62 90 104 126l-16-44 20-26-22-30z" fill="#d7263d"/>' +
    '<path d="M162 92c20-46 104-44 104 22 0 54-62 90-104 126l-10-42 20-28-22-30z" fill="#1b6ca8" transform="translate(4 12)"/>' +
    '<path d="M62 0v36q0 26 26 34M238 0v36q0 26-26 34" fill="none" stroke="#3b3b4f" stroke-width="7"/><circle cx="62" cy="22" r="11" fill="#3b3b4f"/><circle cx="238" cy="22" r="11" fill="#3b3b4f"/>',
);

/** The rocket went up on the last day of the week. */
export const fridayDeploy = svg(
  '<rect width="300" height="300" fill="#2a9d8f"/><rect x="42" y="66" width="216" height="196" rx="14" fill="#fff"/>' +
    '<path d="M42 116V80a14 14 0 0 1 14-14h188a14 14 0 0 1 14 14v36z" fill="#e63946"/>' +
    '<path d="M92 46v38M208 46v38" stroke="#264653" stroke-width="12" stroke-linecap="round"/>' +
    '<text x="150" y="106" text-anchor="middle" font-family="sans-serif" font-weight="700" font-size="30" fill="#fff">FRI</text>' +
    '<g transform="rotate(38 150 190)"><path d="M150 128q28 28 22 78h-44q-6-50 22-78z" fill="#457b9d"/><circle cx="150" cy="172" r="10" fill="#f1faee"/>' +
    '<path d="M128 184l-18 30 20-6zM172 184l18 30-20-6z" fill="#e63946"/><path d="M136 208h28l-14 42z" fill="#f4a261"/></g>' +
    '<g fill="#cfd8dc"><circle cx="88" cy="238" r="16"/><circle cx="110" cy="246" r="13"/><circle cx="70" cy="246" r="11"/></g>',
);

/** A hammock between two palms. */
export const nothingLeftToDo = svg(
  sky('a', '#7fd1c7', '#fbe6b2') + '<circle cx="150" cy="104" r="36" fill="#ffb347"/><path d="M0 214h300v86H0z" fill="#edc77e"/><path d="M0 196h300v22H0z" fill="#3c9fb0"/>' +
    '<path d="M52 262q-10-90 6-166M248 262q10-90-6-166" fill="none" stroke="#7a4a2b" stroke-width="13" stroke-linecap="round"/>' +
    [58, 242].map((x) => [-150, -100, -45, 0, 50].map((turn) =>
      `<path d="M${x} 96q26-24 58-4-34-2-58 4z" fill="#2c7a4b" transform="rotate(${turn} ${x} 96)"/>`).join('')).join('') +
    '<path d="M54 168q96 104 192 0-20 78-96 78t-96-78z" fill="#d1495b"/><circle cx="104" cy="194" r="15" fill="#8c5a3c"/><path d="M118 204q40 26 82 4l-4 16q-40 22-82-6z" fill="#8c5a3c"/>',
);

/** Two clocks, two opinions. */
export const notSyncing = svg(
  '<rect width="300" height="300" fill="#22223b"/>' +
    [[98, 112, 66, '#f2e9e4', 20, 200], [208, 194, 66, '#f7b267', 250, 80]].map(([x, y, r, colour, hour, minute]) =>
      `<circle cx="${x}" cy="${y}" r="${r}" fill="${colour}" stroke="#9a8c98" stroke-width="9"/>` +
      range(12).map((n) => `<path d="M${x} ${Number(y) - 54}v8" stroke="#22223b" stroke-width="4" transform="rotate(${n * 30} ${x} ${y})"/>`).join('') +
      `<path d="M${x} ${y}v-28" stroke="#22223b" stroke-width="8" stroke-linecap="round" transform="rotate(${hour} ${x} ${y})"/>` +
      `<path d="M${x} ${y}v-42" stroke="#c9184a" stroke-width="5" stroke-linecap="round" transform="rotate(${minute} ${x} ${y})"/>`).join(''),
);

/** The drive is waiting. */
export const insertDiskTwo = svg(
  '<rect width="300" height="300" fill="#b9d8c2"/><path d="M84 26h118l20 20v132H84z" fill="#2f4858"/><rect x="112" y="26" width="72" height="42" fill="#c8ced3"/>' +
    '<rect x="102" y="84" width="102" height="76" fill="#fff8e7"/><text x="153" y="144" text-anchor="middle" font-family="sans-serif" font-weight="700" font-size="60" fill="#d1495b">2</text>' +
    '<path d="M26 166h248v100H26z" fill="#e8dcc4"/><path d="M26 254h248v12H26z" fill="#c9b994"/><rect x="60" y="168" width="184" height="15" fill="#2b2b2b"/>' +
    '<circle cx="66" cy="222" r="8" fill="#ff5d3b"/><rect x="190" y="210" width="52" height="24" rx="4" fill="#c9b994"/>',
);

/** Two dice. */
export const evenOrOdd = svg(
  '<rect width="300" height="300" fill="#6a4c93"/>' +
    '<g transform="rotate(-12 104 128)"><rect x="46" y="70" width="116" height="116" rx="20" fill="#fff"/>' +
    [[76, 100], [132, 100], [76, 156], [132, 156]].map(([x, y]) => `<circle cx="${x}" cy="${y}" r="11" fill="#6a4c93"/>`).join('') +
    '</g><g transform="rotate(16 206 196)"><rect x="148" y="138" width="116" height="116" rx="20" fill="#ffca3a"/>' +
    [[178, 168], [206, 196], [234, 224]].map(([x, y]) => `<circle cx="${x}" cy="${y}" r="11" fill="#3d2b56"/>`).join('') + '</g>',
);

/** Nothing at all, at length. */
export const minutesOfZeros = svg(
  '<rect width="300" height="300" fill="#101418"/>' +
    range(30).map((n) =>
      `<ellipse cx="${40 + (n % 5) * 55}" cy="${32 + Math.floor(n / 5) * 48}" rx="12" ry="17" fill="none" stroke="#7bd88f" stroke-width="6" opacity="${(1 - n / 33).toFixed(2)}"/>`).join(''),
);
