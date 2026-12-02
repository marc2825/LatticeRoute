// Read-only subscriptions. A reconnect always starts a new generation of both books.
import { parseArgs } from "node:util";
import { setTimeout as sleep } from "node:timers/promises";

const endpoint = "wss://ws.okx.com/ws/v5/public";
const instruments = ["ETH-USDT", "SOL-USDT"];
const { values } = parseArgs({ options: {
  seconds: { type: "string", default: "60" },
  "test-disconnect-after": { type: "string", default: "0" },
} });
const seconds = Number(values.seconds);
const forceClose = Number(values["test-disconnect-after"]);
if (!Number.isFinite(seconds) || seconds <= 0 || !Number.isSafeInteger(forceClose) || forceClose < 0) {
  throw Error("provide a positive duration and a nonnegative test frame count");
}

const stopAt = performance.now() + seconds * 1000;
const emit = (type, generation, data = {}) => {
  process.stdout.write(JSON.stringify({ type, generation, received_ms: Date.now(), ...data }) + "\n");
};

function stream(generation) {
  return new Promise((resolve) => {
    const socket = new WebSocket(endpoint);
    emit("connect", generation);
    const lastSequence = new Map();
    let lastMessage = performance.now();
    let pingAt = null;
    let updates = 0;
    let finished = false;
    const timer = setInterval(() => {
      const now = performance.now();
      if (now >= stopAt) finish("duration");
      else if (pingAt !== null && now - pingAt >= 8000) finish("heartbeat_timeout");
      else if (pingAt === null && now - lastMessage >= 15000) {
        if (socket.readyState !== WebSocket.OPEN || lastSequence.size !== instruments.length) {
          finish("snapshot_timeout");
          return;
        }
        socket.send("ping");
        pingAt = now;
      }
    }, 250);

    function finish(reason) {
      if (finished) return;
      finished = true;
      clearInterval(timer);
      emit("disconnect", generation, { reason });
      socket.close();
      resolve(lastSequence.size === instruments.length);
    }

    socket.addEventListener("open", () => {
      if (finished) return;
      socket.send(JSON.stringify({ op: "subscribe", args: instruments.map((instId) => ({ channel: "books", instId })) }));
    });
    socket.addEventListener("error", () => finish("transport_error"));
    socket.addEventListener("close", () => finish("transport_close"));
    socket.addEventListener("message", (event) => {
      if (finished) return;
      lastMessage = performance.now();
      if (event.data === "pong") {
        pingAt = null;
        return;
      }
      try {
        const frame = JSON.parse(event.data);
        if (frame.event === "error") {
          finish("subscription_error");
          return;
        }
        if (!frame.action) return;
        const instrument = frame.arg.instId;
        if (frame.arg.channel !== "books" || !instruments.includes(instrument) || frame.data.length !== 1) {
          finish("invalid_frame");
          return;
        }
        const { seqId, prevSeqId, bids, asks } = frame.data[0];
        const previous = lastSequence.get(instrument);
        if (!Number.isSafeInteger(seqId) || seqId < 0 || !Number.isSafeInteger(prevSeqId)) {
          finish("invalid_sequence");
          return;
        }
        if (frame.action === "snapshot" && previous === undefined && prevSeqId === -1) {
          lastSequence.set(instrument, seqId);
        } else if (frame.action === "update" && previous !== undefined && prevSeqId === previous && seqId >= previous
                   && (seqId !== previous || (bids.length === 0 && asks.length === 0))) {
          lastSequence.set(instrument, seqId);
          if (seqId !== previous) updates += 1;
        } else {
          finish("sequence_gap");
          return;
        }
        emit("book", generation, { frame });
        if (generation === 1 && forceClose > 0 && updates >= forceClose && lastSequence.size === instruments.length) {
          finish("test_disconnect");
        }
      } catch {
        finish("invalid_frame");
      }
    });
  });
}

emit("source", 0, { endpoint, instruments });
let backoff = 250;
for (let generation = 1; performance.now() < stopAt; generation += 1) {
  const ready = await stream(generation);
  backoff = ready ? 250 : Math.min(backoff * 2, 5000);
  if (performance.now() < stopAt) await sleep(Math.min(backoff, stopAt - performance.now()));
}
