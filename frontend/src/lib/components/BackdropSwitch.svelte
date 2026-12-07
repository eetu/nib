<script lang="ts">
  // What the artwork is seen against, one press away. It's the DOCUMENT's backdrop — saved and
  // synced with it, never exported — so a dark-theme logo opens on dark for everyone, and an MCP
  // render shows the co-author the surface the human is looking at. Segmented rather than a
  // select: the choice changes what you're looking at, so the alternatives stay in view.
  import { editor } from "$lib/stores/document.svelte";

  // The colours match the MCP `backdrop` keywords, so "dark" means one thing on either side.
  const PRESETS = [
    { id: "checker", color: null, title: "transparent backdrop" },
    { id: "light", color: "#ffffff", title: "light backdrop" },
    { id: "dark", color: "#14161a", title: "dark backdrop" },
  ] as const;

  const backdrop = $derived(editor.doc?.backdrop ?? null);
  // A colour MCP set that isn't a preset still gets a swatch, or the switcher would claim no
  // backdrop is set while the canvas plainly shows one.
  const custom = $derived(backdrop && !PRESETS.some((p) => p.color === backdrop) ? backdrop : null);
</script>

<div class="seg" role="group" aria-label="backdrop">
  {#each PRESETS as p (p.id)}
    <button
      class:on={backdrop === p.color}
      title={p.title}
      aria-label={p.title}
      aria-pressed={backdrop === p.color}
      disabled={!editor.hasDocument}
      onclick={() => editor.setBackdrop(p.color)}
    >
      <span class="swatch {p.id}"></span>
    </button>
  {/each}
  {#if custom}
    <button class="on" title="backdrop {custom}" aria-label="backdrop {custom}" aria-pressed="true">
      <span class="swatch" style:background={custom}></span>
    </button>
  {/if}
</div>

<style>
  .seg {
    display: flex;
    gap: 2px;
    padding: 2px;
    border: 1px solid var(--halo-border);
    border-radius: var(--halo-radius);
    background: var(--halo-bg-light);
  }

  button {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 26px;
    height: 24px;
    padding: 0;
    border: 0;
    border-radius: 4px;
    background: none;
  }

  button:disabled {
    opacity: 0.45;
  }

  button:hover:not(.on, :disabled) {
    background: var(--halo-bg-main);
  }

  button.on {
    background: var(--halo-accent-soft);
    box-shadow: inset 0 0 0 1px var(--halo-accent);
  }

  .swatch {
    width: 13px;
    height: 13px;
    border-radius: 3px;
    box-shadow: inset 0 0 0 1px rgba(128, 128, 128, 0.45);
  }

  .swatch.checker {
    background: repeating-conic-gradient(#c7c7c7 0% 25%, #ffffff 0% 50%) 50% / 7px 7px;
  }

  .swatch.light {
    background: #ffffff;
  }

  .swatch.dark {
    background: #14161a;
  }
</style>
