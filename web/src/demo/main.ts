// The app with a simulated speaker, for the website: `npm run build:demo`.

import './install';
import '../main';
import './demo.css';

// Not where it is shown inside another page, or photographed.
if (window.self === window.top) {
  const note = document.createElement('p');
  note.className = 'demo';
  const home = document.createElement('a');
  home.href = '../';
  home.textContent = 'libretouch';
  note.append('Demo of ', home, ' · simulated speaker, no sound');
  document.body.prepend(note);
  document.documentElement.classList.add('noted');
}
