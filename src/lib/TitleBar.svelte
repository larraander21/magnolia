<script>
  import { getCurrentWindow } from "@tauri-apps/api/window";
  import SearchBar from "./SearchBar.svelte";
  import SettingsPanel from "./SettingsPanel.svelte";
  import { isMacOS, isMobile, isAndroidTV } from "./utils/platform.js";

  export let searchActive = false;
  export let settingsActive = false;
  export let accentColor = null;
  export let immersive = false;
  const appWindow = isMobile || isAndroidTV ? null : getCurrentWindow();

  $: if (isMobile && searchActive && settingsActive) {
    settingsActive = false;
  }

  function goHome() {
    searchActive = false;
    settingsActive = false;
    window.dispatchEvent(new CustomEvent("goHome"));
  }

  async function minimizeWindow() {
    await appWindow?.minimize();
  }

  async function maximizeWindow() {
    if (!appWindow) return;
    if (isMacOS) {
      // On macOS, use fullscreen instead of maximize
      const isFullscreen = await appWindow.isFullscreen();
      await appWindow.setFullscreen(!isFullscreen);
    } else {
      await appWindow.toggleMaximize();
    }
  }

  async function closeWindow() {
    await appWindow?.close();
  }

  function hexToRgb(hex) {
    if (!hex) return "255, 255, 255";
    hex = hex.replace("#", "");
    const r = parseInt(hex.substring(0, 2), 16);
    const g = parseInt(hex.substring(2, 4), 16);
    const b = parseInt(hex.substring(4, 6), 16);
    return `${r}, ${g}, ${b}`;
  }
</script>

<div
  class="titlebar"
  class:immersive-mode={immersive}
  class:mobile-titlebar={isMobile}
  data-tauri-drag-region={!isMobile && !isAndroidTV ? "" : undefined}
  style={accentColor
    ? `--dynamic-accent: ${accentColor}; background: linear-gradient(135deg, rgba(${hexToRgb(accentColor)}, 0.35), rgba(10, 10, 10, 0.95));`
    : ""}
>
  {#if isMobile}
    <button
      type="button"
      class="logo-btn"
      on:click={goHome}
      aria-label="Home"
    >
      <span class="logo"></span>
    </button>
    {#if !immersive}
      <div class="titlebar-mobile-search">
        <SearchBar bind:searchActive />
      </div>
      <div class="titlebar-mobile-right">
        <SettingsPanel bind:settingsActive />
      </div>
    {/if}
  {:else if isMacOS}
    <div class="titlebar-center">
      {#if !immersive}
        <SearchBar bind:searchActive />
      {/if}
    </div>
    <div class="titlebar-right">
      {#if !immersive}
        <SettingsPanel bind:settingsActive />
      {/if}
      <button type="button" class="logo-btn" on:click={goHome} aria-label="Home">
        <span class="logo"></span>
      </button>
    </div>
  {:else}
    <div class="titlebar-left">
      <button
        type="button"
        class="logo-btn"
        tabindex={isAndroidTV ? -1 : undefined}
        on:click={goHome}
        aria-label="Home"
      >
        <span class="logo"></span>
      </button>
      {#if !immersive}
        <SearchBar bind:searchActive />
      {/if}
    </div>
    <div class="titlebar-right">
      {#if !immersive}
        <SettingsPanel bind:settingsActive />
      {/if}
    </div>
    {#if !isAndroidTV}
      <div class="titlebar-controls windows window-controls">
        <button
          class="titlebar-button minimize"
          on:click={minimizeWindow}
          aria-label="Minimize"
        >
          <i class="ri-subtract-line"></i>
        </button>
        <button
          class="titlebar-button maximize"
          on:click={maximizeWindow}
          aria-label="Maximize"
        >
          <i class="ri-stop-line"></i>
        </button>
        <button
          class="titlebar-button close"
          on:click={closeWindow}
          aria-label="Close"
        >
          <i class="ri-close-line"></i>
        </button>
      </div>
    {/if}
  {/if}
</div>
