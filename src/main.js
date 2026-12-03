import './styles/main.css'
import './styles/video-player.css'
import './styles/search.css'
import './styles/home.css'
import './styles/media-detail.css'
import './styles/view-all.css'
import './styles/torrent-debug.css'
import './styles/file-selector.css'
import './styles/fonts.css'
import './styles/tv.css'
import 'remixicon/fonts/remixicon.css'
import { mount } from 'svelte'
import { invoke } from '@tauri-apps/api/core'
import App from './App.svelte'
import {
  isMacOS,
  isIOS,
  isAndroid,
  isAndroidTV,
  isMobile,
  initPlatform,
} from './lib/utils/platform.js'
import { initTvNavigation } from './lib/utils/tvNavigation.js'

document.addEventListener('contextmenu', (e) => e.preventDefault());

async function bootstrap() {
  await initPlatform();

  // Tag the document root with the current platform so CSS can apply
  // platform-specific rules (e.g. traffic-light padding on macOS,
  // safe-area and touch layout on iOS/Android phones, 10-foot D-Pad focus on Android TV).
  if (isMacOS) {
    document.documentElement.classList.add('macos');
  }
  if (isIOS) {
    document.documentElement.classList.add('ios');
  }
  if (isAndroid) {
    document.documentElement.classList.add('android');
  }
  if (isAndroidTV) {
    document.documentElement.classList.add('tv');
    initTvNavigation();
  }
  if (isMobile) {
    document.documentElement.classList.add('mobile');
  }

  if (isIOS || isAndroid) {
    const syncSafeArea = () => invoke('sync_safe_area').catch(() => {});
    syncSafeArea();
    window.addEventListener('resize', syncSafeArea);
    window.addEventListener('orientationchange', () => {
      syncSafeArea();
      setTimeout(syncSafeArea, 250);
    });
  }

  mount(App, {
    target: document.getElementById('app'),
  });
}

bootstrap();

;(() => { let n = 0; const t0 = performance.now(); const tick = (t) => { n++; if (t - t0 < 2000) requestAnimationFrame(tick); else console.log('[fps-probe]', Math.round(n / ((t - t0) / 1000))); }; setTimeout(() => requestAnimationFrame(tick), 1500); })();
