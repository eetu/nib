<script lang="ts">
  import ClipboardPaste from "@lucide/svelte/icons/clipboard-paste";
  import Copy from "@lucide/svelte/icons/copy";
  import Download from "@lucide/svelte/icons/download";
  import File from "@lucide/svelte/icons/file";
  import FilePlus from "@lucide/svelte/icons/file-plus";
  import FolderOpen from "@lucide/svelte/icons/folder-open";
  import Magnet from "@lucide/svelte/icons/magnet";
  import Redo2 from "@lucide/svelte/icons/redo-2";
  import Save from "@lucide/svelte/icons/save";
  import SaveAll from "@lucide/svelte/icons/save-all";
  import Settings from "@lucide/svelte/icons/settings";
  import Undo2 from "@lucide/svelte/icons/undo-2";

  import { BACKEND } from "$lib/backend/flag";
  import { editor } from "$lib/stores/document.svelte";
  import { tools } from "$lib/stores/tool.svelte";
  import { workspace } from "$lib/stores/workspace.svelte";

  import BackdropSwitch from "./BackdropSwitch.svelte";
  import Popover from "./Popover.svelte";
  import Wordmark from "./Wordmark.svelte";

  let {
    onPaste,
    onOpenFile,
    onSettings,
  }: { onPaste: () => void; onOpenFile: () => void; onSettings: () => void } = $props();

  let copied = $state(false);

  async function copySvg() {
    await navigator.clipboard.writeText(editor.toSvg());
    copied = true;
    setTimeout(() => (copied = false), 1200);
  }
</script>

<header class="topbar">
  <Wordmark />

  <div class="vsep"></div>

  <div class="group">
    <button
      class="icon-btn"
      title="new drawing"
      aria-label="new"
      onclick={() => void workspace.newDocument()}
    >
      <File size={18} />
    </button>
    {#if workspace.foldersSupported}
      <button
        class="icon-btn"
        title="open folder"
        aria-label="open folder"
        onclick={() => workspace.openFolder()}
      >
        <FolderOpen size={18} />
      </button>
    {/if}
    <button class="icon-btn" title="open file" aria-label="open file" onclick={onOpenFile}>
      <FilePlus size={18} />
    </button>
    <button class="icon-btn" title="paste svg" aria-label="paste svg" onclick={onPaste}>
      <ClipboardPaste size={18} />
    </button>
  </div>

  <div class="vsep"></div>

  <div class="group">
    <button
      class="icon-btn"
      title="undo (⌘Z)"
      aria-label="undo"
      onclick={() => editor.undo()}
      disabled={!editor.canUndo}
    >
      <Undo2 size={18} />
    </button>
    <button
      class="icon-btn"
      title="redo (⇧⌘Z)"
      aria-label="redo"
      onclick={() => editor.redo()}
      disabled={!editor.canRedo}
    >
      <Redo2 size={18} />
    </button>
  </div>

  <div class="filename">
    {#if editor.hasDocument}
      <span class="name">{editor.fileName ?? "untitled.svg"}</span>
      {#if editor.dirty}
        <span class="dot" title="unsaved changes"></span>
      {/if}
    {/if}
    <!-- Connected mode only, and dynamically imported so the standalone build ships none of the
         backend code. Outside the hasDocument test on purpose: it's what re-opens the project on
         load, so gating it on a document already being there would be circular. -->
    {#if BACKEND}
      {#await import("./ProjectLink.svelte") then M}
        <M.default />
      {/await}
    {/if}
  </div>

  <div class="group">
    <BackdropSwitch />
    <Popover icon={Magnet} title="snap & grid" align="right">
      <label class="snaprow">
        <input type="checkbox" bind:checked={tools.snapEnabled} /> snap to points
      </label>
      <label class="snaprow sub">
        radius <input type="number" min="2" max="40" bind:value={tools.snapThresholdPx} /> px
      </label>
      <label class="snaprow">
        <input type="checkbox" bind:checked={tools.gridEnabled} /> snap to grid
      </label>
      <label class="snaprow sub">
        size <input type="number" min="1" max="200" bind:value={tools.gridSize} />
      </label>
      <label class="snaprow">
        <input type="checkbox" bind:checked={tools.guidesEnabled} /> smart guides
      </label>
    </Popover>
    <button class="icon-btn" title="settings" aria-label="settings" onclick={onSettings}>
      <Settings size={18} />
    </button>
  </div>

  <div class="vsep"></div>

  <div class="group">
    <button
      class="icon-btn"
      title={copied ? "copied" : "copy svg"}
      aria-label="copy svg"
      onclick={copySvg}
      disabled={!editor.hasDocument}
      class:ok={copied}
    >
      <Copy size={18} />
    </button>
    <button
      class="icon-btn"
      title="save as…"
      aria-label="save as"
      onclick={() => workspace.saveAs()}
      disabled={!editor.hasDocument || workspace.busy}
    >
      <SaveAll size={18} />
    </button>
    <button
      class="save"
      onclick={() => workspace.save()}
      disabled={!editor.hasDocument || workspace.busy || (workspace.savesInPlace && !editor.dirty)}
    >
      {#if workspace.savesInPlace}
        <Save size={16} />save
      {:else}
        <Download size={16} />download
      {/if}
    </button>
  </div>
</header>

<style>
  .topbar {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 6px 12px;
    height: 46px;
    background: var(--halo-bg-main);
    border-bottom: 1px solid var(--halo-border);
  }

  .group {
    display: flex;
    align-items: center;
    gap: 4px;
  }

  /* Vertical divider between clusters — the header's echo of the tool rail's separators. */
  .vsep {
    width: 1px;
    height: 20px;
    background: var(--halo-border);
  }

  /* The document title takes the middle space (so the output cluster sits at the far right without
     an auto-margin hack) and truncates gracefully on narrow windows. */
  .filename {
    flex: 1;
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 6px;
    min-width: 0;
    color: var(--halo-text-muted);
    font-family: var(--halo-font-heading);
    font-size: 12px;
  }

  .filename .name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--halo-accent);
  }

  .icon-btn.ok {
    color: var(--halo-connected);
  }

  .save {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 30px;
    padding: 0 12px;
    border: none;
    border-radius: var(--halo-radius);
    background: var(--halo-accent);
    color: #fff;
    font-weight: 500;
  }

  .save:hover:not(:disabled) {
    filter: brightness(1.05);
  }

  /* Snap/grid popover rows. */
  .snaprow {
    display: flex;
    align-items: center;
    gap: 6px;
    margin-bottom: 6px;
  }

  .snaprow:last-child {
    margin-bottom: 0;
  }

  .snaprow.sub {
    padding-left: 20px;
    color: var(--halo-text-muted);
  }

  .snaprow input[type="number"] {
    width: 56px;
  }
</style>
