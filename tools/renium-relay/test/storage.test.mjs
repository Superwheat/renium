// Runs the relay in Cloudflare's local runtime: a room has to be the same
// after the relay was put away, whatever its size.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import * as decoding from "lib0/decoding";
import * as encoding from "lib0/encoding";
import * as syncProtocol from "y-protocols/sync";
import * as Y from "yjs";

const relay = path.resolve(process.env.RELAY ?? path.join(path.dirname(fileURLToPath(import.meta.url)), ".."));
const port = Number(process.env.RELAY_PORT ?? 18787);
const wait = (ms) => new Promise((done) => setTimeout(done, ms));

async function start(state) {
  const wrangler = path.join(relay, "node_modules", "wrangler", "bin", "wrangler.js");
  const child = spawn(process.execPath, [wrangler, "dev", "--port", String(port), "--persist-to", state], {
    cwd: relay,
    detached: process.platform !== "win32",
    env: { ...process.env, WRANGLER_SEND_METRICS: "false", CI: "1" },
    stdio: "ignore",
    windowsHide: true,
  });
  for (let tries = 0; tries < 300; tries += 1) {
    const answer = await fetch(`http://127.0.0.1:${port}/`).catch(() => undefined);
    if (answer?.status === 200) {
      return async () => {
        const over = new Promise((done) => child.once("exit", done));
        process.kill(process.platform === "win32" ? child.pid : -child.pid, "SIGTERM");
        await over;
      };
    }
    await wait(100);
  }
  throw new Error("The relay did not start");
}

function join(room) {
  const doc = new Y.Doc();
  const socket = new WebSocket(`ws://127.0.0.1:${port}/rooms/${room}?token=0123456789`);
  socket.binaryType = "arraybuffer";
  const send = (write) => {
    const encoder = encoding.createEncoder();
    encoding.writeVarUint(encoder, 0);
    write(encoder);
    socket.send(encoding.toUint8Array(encoder));
  };
  const synced = new Promise((done, fail) => {
    socket.onerror = () => fail(new Error("The room was not reached"));
    socket.onclose = (event) => fail(new Error(`The room closed: ${event.code} ${event.reason}`));
    socket.onopen = () => send((encoder) => syncProtocol.writeSyncStep1(encoder, doc));
    socket.onmessage = ({ data }) => {
      const decoder = decoding.createDecoder(new Uint8Array(data));
      if (decoding.readVarUint(decoder) !== 0) {
        return;
      }
      const encoder = encoding.createEncoder();
      encoding.writeVarUint(encoder, 0);
      const kind = syncProtocol.readSyncMessage(decoder, encoder, doc, "relay");
      if (encoding.length(encoder) > 1) {
        socket.send(encoding.toUint8Array(encoder));
      }
      if (kind === syncProtocol.messageYjsSyncStep2) {
        done();
      }
    };
  });
  doc.on("update", (update, origin) => {
    if (origin !== "relay") {
      send((encoder) => syncProtocol.writeUpdate(encoder, update));
    }
  });
  return { doc, synced, leave: () => socket.close() };
}

test("a room of any size is there again after the relay was put away", { timeout: 60_000 }, async () => {
  const state = mkdtempSync(path.join(tmpdir(), "renium-relay-"));
  let stop = await start(state);
  try {
    const host = join("room-storage");
    await host.synced;
    const files = host.doc.getMap("files");
    const big = new Uint8Array(3_000_000).map((_, at) => (at * 31) % 251);
    files.set("small", "first");
    files.set("big", big);
    // Enough changes for the relay to write the room anew.
    for (let turn = 0; turn < 260; turn += 1) {
      files.set("small", `turn ${turn}`);
    }
    const witness = join("room-storage");
    await witness.synced;
    for (let tries = 0; witness.doc.getMap("files").get("small") !== "turn 259" && tries < 300; tries += 1) {
      await wait(100);
    }
    host.leave();
    witness.leave();
    await wait(500);
    await stop();
    stop = await start(state);
    const guest = join("room-storage");
    await guest.synced;
    const there = guest.doc.getMap("files");
    assert.equal(there.get("small"), "turn 259");
    assert.deepEqual(there.get("big"), big);
    guest.leave();
  } finally {
    await stop();
    rmSync(state, { recursive: true, force: true, maxRetries: 5 });
  }
});
