import { WebSocket } from "ws";
import { RELAY_URL } from "../../lib/env.js";
import { wait } from "../../lib/poll.js";
import { connect } from "../../lib/ws.js";

export async function testWebSocketMessageDelivery() {
  console.log("Testing WebSocket message delivery (websocket_message handler)...");
  const ws = new WebSocket(RELAY_URL);

  return new Promise((resolve, reject) => {
    const timeout = setTimeout(() => {
      ws.close();
      reject(new Error(
        "No response received: websocket_message handler is NOT being called. "
        + "The DO accepts the WebSocket upgrade but the runtime never delivers messages to the handler."
      ));
    }, 3000);

    ws.on("open", () => {
      console.log("  Connected, sending REQ...");
      ws.send(JSON.stringify(["REQ", "test-ws", { kinds: [1] }]));
    });

    ws.on("message", (data) => {
      clearTimeout(timeout);
      console.log("  Response received:", data.toString().substring(0, 120));
      console.log("✅ websocket_message handler is delivering messages.");
      ws.close();
      resolve();
    });

    ws.on("error", (err) => {
      clearTimeout(timeout);
      reject(err);
    });
  });
}

/** Without an answer the client waits 10 s and then reports 1006, a lost connection. */
export async function testCloseIsAnswered() {
  console.log("\n--- Testing that the relay answers a client's close ---");
  for (const code of [1000, 4001, undefined]) {
    const ws = await connect(RELAY_URL);
    const closed = new Promise((resolve) => ws.once("close", resolve));
    ws.close(code);
    const answer = await Promise.race([closed, wait(5000).then(() => "no answer")]);
    if (answer !== 1000) throw new Error(`close(${code}): expected code 1000, got ${answer}`);
  }
  console.log("✅ A normal close completes at once with code 1000.");
}
