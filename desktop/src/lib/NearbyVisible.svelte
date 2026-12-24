<script lang="ts">
  /** Visible to LocalSend and Quick Share users nearby, for ten minutes at a time. */
  import { onMount } from 'svelte';
  import { api, errText } from '$lib/api';

  let { allowed, say }: { allowed: boolean; say: (t: string, err?: boolean) => void } = $props();

  let left = $state<number | null>(null);
  const shown = $derived(left === null ? '' : left >= 60 ? `${Math.ceil(left / 60)} min left` : `${left} s left`);

  onMount(() => {
    const look = () => api.nearbyVisible().then((v) => (left = v)).catch(() => {});
    look();
    const t = setInterval(look, 1000);
    return () => clearInterval(t);
  });

  async function set(seconds: number) {
    try {
      left = await api.nearbyShow(seconds);
    } catch (e) {
      say(errText(e), true);
    }
  }
</script>

<div class="grow">
  <div class="name">Receive from people nearby</div>
  <div class="sub">
    {#if left !== null}
      Visible now, <span class="num">{shown}</span>. You always get asked first.
    {:else if allowed}
      Hidden. Turn it on when somebody without Zima Connect wants to send you something.
    {:else}
      Turn on LocalSend or Quick Share below to use this.
    {/if}
  </div>
</div>
{#if left !== null}
  <button class="btn btn-secondary" onclick={() => set(0)}>Hide now</button>
{:else}
  <button class="btn btn-secondary" disabled={!allowed} onclick={() => set(600)}>Show for 10 minutes</button>
{/if}
