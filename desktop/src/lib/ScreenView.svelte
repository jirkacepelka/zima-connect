<script lang="ts">
  import { onMount } from 'svelte';
  import Icon from '$lib/Icon.svelte';
  import { api, errText, type ScreenPicture } from '$lib/api';

  let { peerId, name, say }: { peerId: string; name: string; say: (t: string, err?: boolean) => void } = $props();

  let problem = $state('');
  let control = $state(false);
  let ratio = $state(9 / 19.5);
  let canvas: HTMLCanvasElement | undefined = $state();
  let fps = $state(0);
  let waiting = $state(false);

  // H.264 from the phone, decoded by the system (WebCodecs) and drawn at once.
  // They come as one stream; the phone adapts the quality to the line by itself.
  onMount(() => {
    let alive = true;
    let decoder: VideoDecoder | null = null;
    let cfg = '';
    let whole = false; // the last pictures were decoded without a gap
    let shown = 0;
    const timer = setInterval(() => {
      fps = shown;
      shown = 0;
    }, 1000);
    function decoderFor(codec: string) {
      if (decoder && decoder.state !== 'closed' && cfg === codec) return decoder;
      decoder?.close();
      cfg = codec;
      whole = false;
      decoder = new VideoDecoder({
        output: (f) => {
          if (canvas) {
            if (canvas.width !== f.displayWidth) canvas.width = f.displayWidth;
            if (canvas.height !== f.displayHeight) canvas.height = f.displayHeight;
            canvas.getContext('2d')!.drawImage(f, 0, 0);
          }
          f.close();
          shown++;
        },
        error: (e) => {
          problem = 'Could not play the video: ' + e.message;
          whole = false;
          decoder = null;
        }
      });
      decoder.configure({ codec, optimizeForLatency: true, avc: { format: 'annexb' } } as VideoDecoderConfig);
      return decoder;
    }
    function show(p: ScreenPicture) {
      if (!alive) return;
      problem = '';
      waiting = false;
      if (p.width && p.height) ratio = p.width / p.height;
      const d = decoderFor(p.codec);
      // Too far behind: wait for the next complete picture.
      if (d.decodeQueueSize > 6) whole = false;
      if (!p.key && !whole) return;
      whole = true;
      d.decode(new EncodedVideoChunk({ type: p.key ? 'key' : 'delta', timestamp: p.ts, data: p.data }));
    }
    (async () => {
      if (typeof VideoDecoder === 'undefined') {
        problem = 'This computer cannot play video here (WebCodecs is missing). Update the app or Windows.';
        return;
      }
      try {
        const s = (await api.screenOp(peerId, { op: 'status' })) as { control?: boolean; sharing?: boolean };
        control = !!s.control;
        if (!s.sharing) {
          // Not shared yet: the phone shows a request, and sharing starts when it is allowed there.
          waiting = true;
          await api.screenOp(peerId, { op: 'ask' });
        }
      } catch {
        /* the video request below shows the reason */
      }
      while (alive) {
        try {
          await api.screenWatch(peerId, show);
          if (alive) problem = 'The phone stopped sharing its screen.';
        } catch (e) {
          problem = waiting ? 'Waiting for you to allow it on the phone…' : errText(e);
        }
        whole = false;
        if (alive) await new Promise((r) => setTimeout(r, 1500));
      }
    })();
    return () => {
      alive = false;
      api.screenUnwatch().catch(() => {});
      clearInterval(timer);
      decoder?.close();
    };
  });

  async function send(op: Parameters<typeof api.screenOp>[1]) {
    try {
      await api.screenOp(peerId, op);
    } catch (e) {
      say(errText(e), true);
    }
  }

  // Click = tap, press and hold = long press, drag = swipe.
  let down: { x: number; y: number; t: number } | null = null;
  const at = (e: PointerEvent) => {
    const r = canvas!.getBoundingClientRect();
    return { x: Math.min(1, Math.max(0, (e.clientX - r.left) / r.width)), y: Math.min(1, Math.max(0, (e.clientY - r.top) / r.height)) };
  };
  function pdown(e: PointerEvent) {
    if (e.button !== 0) return;
    (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
    down = { ...at(e), t: performance.now() };
  }
  function pup(e: PointerEvent) {
    if (!down) return;
    const a = down;
    const b = at(e);
    down = null;
    const ms = performance.now() - a.t;
    if (Math.hypot(b.x - a.x, b.y - a.y) > 0.015) send({ op: 'swipe', x1: a.x, y1: a.y, x2: b.x, y2: b.y, ms: Math.round(Math.min(Math.max(ms, 80), 1200)) });
    else if (ms > 500) send({ op: 'hold', x: a.x, y: a.y });
    else send({ op: 'tap', x: a.x, y: a.y });
  }
  function wheel(e: WheelEvent) {
    e.preventDefault();
    const d = Math.sign(e.deltaY) * 0.3;
    send({ op: 'swipe', x1: 0.5, y1: 0.5 + d / 2, x2: 0.5, y2: 0.5 - d / 2, ms: 220 });
  }
</script>

<div class="wrap">
  {#if problem && !fps}
    <div class="note"><Icon name="alert" size={18} /> {problem}</div>
  {:else}
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <canvas bind:this={canvas} aria-label="Screen of {name}" class:live={control} style="aspect-ratio:{ratio}" onpointerdown={pdown} onpointerup={pup} onwheel={wheel}></canvas>
    {#if problem}<div class="note small">{problem}</div>{/if}
    <div class="keys">
      <button class="btn btn-secondary" disabled={!control} onclick={() => send({ op: 'key', name: 'back' })}>Back</button>
      <button class="btn btn-secondary" disabled={!control} onclick={() => send({ op: 'key', name: 'home' })}>Home</button>
      <button class="btn btn-secondary" disabled={!control} onclick={() => send({ op: 'key', name: 'recents' })}>Recent apps</button>
      <button class="btn btn-secondary" disabled={!control} onclick={() => send({ op: 'key', name: 'notifications' })}>Notifications</button>
      <span class="sub num fps">{fps} fps</span>
    </div>
    {#if !control}<div class="sub">Viewing only. To touch it from here, turn on Zima Connect in the phone's Accessibility settings.</div>{/if}
  {/if}
</div>

<style>
  .wrap {
    display: grid;
    justify-items: center;
    gap: 12px;
    padding: 12px;
  }
  canvas {
    height: calc(100vh - 110px);
    max-width: 100%;
    border-radius: var(--radius-card);
    background: var(--raised);
    box-shadow: 0 0 0 1px var(--border), 0 12px 32px -16px rgb(0 0 0 / 0.5);
    user-select: none;
    touch-action: none;
  }
  canvas.live {
    cursor: pointer;
  }
  .note {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 28px 10px;
    color: var(--muted);
    text-align: center;
  }
  .note.small {
    padding: 0;
    font-size: 13px;
  }
  .keys {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
    justify-content: center;
    align-items: center;
  }
  .fps {
    margin-left: 6px;
  }
</style>
