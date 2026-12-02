// Two overlapping, read-only subscriptions to the public OKX spot depth feed.
const endpoint = "wss://ws.okx.com/ws/v5/public";
const instrument = process.argv[2] ?? "ETH-USDT";
if (!/^[A-Z0-9]+-[A-Z0-9]+$/.test(instrument)) throw Error("expected a spot instrument such as ETH-USDT");

function collect(count, onUpdate) {
  return new Promise((resolve, reject) => {
    const socket = new WebSocket(endpoint);
    const messages = [];
    let updates = 0;
    const timeout = setTimeout(() => fail(Error("public book capture timed out")), 20_000);

    function fail(error) {
      clearTimeout(timeout);
      socket.close();
      reject(error);
    }

    socket.addEventListener("open", () => {
      socket.send(JSON.stringify({op: "subscribe", args: [{channel: "books", instId: instrument}]}));
    });
    socket.addEventListener("error", (event) => fail(Error(event.message || "public WebSocket error")));
    socket.addEventListener("close", () => fail(Error("public book stream closed")));
    socket.addEventListener("message", (event) => {
      try {
        const message = JSON.parse(event.data);
        if (message.event === "error") throw Error(message.msg);
        if (!message.action) return;
        if (message.arg.channel !== "books" || message.arg.instId !== instrument || message.data.length !== 1) {
          throw Error("unexpected public depth message");
        }
        const frame = message.data[0];
        if (!Number.isSafeInteger(frame.seqId) || !Number.isSafeInteger(frame.prevSeqId)) {
          throw Error("depth sequence is outside the exact JS integer range");
        }
        if (!messages.length) {
          if (message.action !== "snapshot" || frame.prevSeqId !== -1) throw Error("expected an initial snapshot");
        } else {
          const previous = messages.at(-1).data[0].seqId;
          if (message.action !== "update" || frame.prevSeqId !== previous || frame.seqId < previous) {
            throw Error("public book capture lost sequence continuity");
          }
        }
        messages.push(message);
        if (message.action === "update" && frame.seqId !== frame.prevSeqId) {
          updates += 1;
          onUpdate?.(updates);
        }
        if (updates === count) {
          clearTimeout(timeout);
          socket.close();
          resolve(messages);
        }
      } catch (error) {
        fail(error);
      }
    });
  });
}

const started = new Date().toISOString();
let startSecond;
const second = new Promise((resolve) => { startSecond = () => resolve(collect(6)); });
const [first, resubscription] = await Promise.all([
  collect(24, (updates) => { if (updates === 5) startSecond(); }), second,
]);
const replacement = resubscription[0].data[0].seqId;
if (!first.slice(5).some((frame) => frame.data[0].seqId === replacement)) {
  throw Error("the subscriptions have no common sequence at the new snapshot");
}
process.stdout.write(JSON.stringify({
  version: 1, endpoint, instrument, started_utc: started, streams: [first, resubscription],
}) + "\n");
