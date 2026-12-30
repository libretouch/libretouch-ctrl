// Covers of the demo's albums, and logos of its stations. The music and the
// stations are invented, and their pictures are drawn here.

import { range, svg } from './svg';

/** "Long Way to Userspace": a road into the mountains, at sunset. */
export const road = svg(
  '<defs><linearGradient id="s" x2="0" y2="1"><stop stop-color="#241a4d"/><stop offset=".45" stop-color="#c2417c"/>' +
    '<stop offset=".75" stop-color="#f7a145"/></linearGradient></defs><rect width="300" height="300" fill="url(#s)"/>' +
    '<circle cx="150" cy="118" r="62" fill="#ffd98a"/>' +
    '<path d="M0 190 62 118l38 40 44-52 52 60 40-34 64 58v110H0z" fill="#5b2a63"/>' +
    '<path d="M0 200q80-28 150-14t150 2v112H0z" fill="#241a4d"/>' +
    '<path d="M150 186q-30 18 14 34t-34 36-30 44h110q0-26 14-44t-44-36-24-34z" fill="#4a3f78"/>' +
    '<path d="M152 190q-20 14 20 30t-20 38-4 42" fill="none" stroke="#ffd98a" stroke-width="3" stroke-dasharray="9 9"/>',
);

/** "Ripples in the Buffer": rings on the water. */
export const ripples = svg(
  '<rect width="300" height="300" fill="#0d3b45"/>' +
    range(9).map((n) => `<circle cx="195" cy="110" r="${230 - n * 25}" fill="${n % 2 ? '#14606b' : '#0d3b45'}"/>`).join('') +
    '<path d="M195 58q-24 34-24 50a24 24 0 0 0 48 0q0-16-24-50z" fill="#f3e9d2"/>',
);

/** "Last Light in the Office": the one window that is still lit. */
export const office = svg(
  '<rect width="300" height="300" fill="#1c2740"/><circle cx="238" cy="58" r="24" fill="#e8e2cf"/>' +
    '<path d="M0 170h70v130H0zM220 140h80v160h-80z" fill="#2b3a5c"/><rect x="62" y="70" width="166" height="230" fill="#3a4d78"/>' +
    range(20).map((n) =>
      `<rect x="${80 + (n % 4) * 36}" y="${90 + Math.floor(n / 4) * 40}" width="22" height="24" fill="${n === 10 ? '#ffd36b' : '#24314f'}"/>`).join(''),
);

/** "Idle Loop Radio": a loop, asleep. */
export const idle = svg(
  '<rect width="300" height="300" fill="#3f7d6e"/><path d="M150 170c-28-42-96-42-96 0s68 42 96 0 96-42 96 0-68 42-96 0z" fill="none" stroke="#fff" stroke-width="20"/>' +
    '<path d="M178 92h26l-26 30h26M216 52h34l-34 38h34" fill="none" stroke="#cfe9df" stroke-width="8" stroke-linejoin="round" stroke-linecap="round"/>',
);

/** "Kernel Panic FM": a grain of corn that has seen something. */
export const panic = svg(
  '<rect width="300" height="300" fill="#b8402f"/>' +
    range(12).map((n) => `<path d="M150 150 136-60h28z" fill="#cc5340" transform="rotate(${n * 30} 150 150)"/>`).join('') +
    '<path d="M150 48c62 0 84 62 74 118-8 48-44 88-74 88s-66-40-74-88C66 110 88 48 150 48z" fill="#ffcf4a"/>' +
    '<path d="M150 254c-20 0-42-18-56-44 30 16 82 16 112 0-14 26-36 44-56 44z" fill="#fff0c2"/>' +
    '<circle cx="122" cy="122" r="20" fill="#fff"/><circle cx="178" cy="122" r="20" fill="#fff"/>' +
    '<circle cx="122" cy="122" r="7" fill="#3b1a12"/><circle cx="178" cy="122" r="7" fill="#3b1a12"/><ellipse cx="150" cy="177" rx="15" ry="21" fill="#3b1a12"/>',
);

/** "Bitrot Classics": a diskette with moss on it. */
export const bitrot = svg(
  '<rect width="300" height="300" fill="#d9c7a0"/><path d="M58 52h160l28 28v168H58z" fill="#3d4148"/>' +
    '<rect x="98" y="52" width="96" height="66" fill="#b9bec6"/><rect x="160" y="62" width="20" height="46" fill="#3d4148"/>' +
    '<rect x="82" y="150" width="140" height="98" fill="#f4eedd"/><path d="M96 174h112M96 196h112M96 218h70" stroke="#b7a987" stroke-width="5"/>' +
    [[70, 232, 26], [98, 246, 18], [232, 98, 20], [224, 122, 13], [212, 238, 15], [66, 200, 13]].map(([x, y, r]) =>
      `<circle cx="${x}" cy="${y}" r="${r}" fill="#6f8f3c"/><circle cx="${x - r / 4}" cy="${y - r / 4}" r="${r / 3}" fill="#93b356"/>`).join(''),
);

/** "Four Zeros Radio": just that. */
export const zeros = svg(
  '<rect width="300" height="300" fill="#2b3a55"/>' +
    range(4).map((n) => `<ellipse cx="${95 + (n % 2) * 110}" cy="${90 + Math.floor(n / 2) * 120}" rx="30" ry="42" fill="none" stroke="${['#fff', '#e9a23b', '#6cb4d6', '#fff'][n]}" stroke-width="15"/>`).join(''),
);
