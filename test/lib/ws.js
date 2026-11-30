import { WebSocket } from "ws";
import { wait } from "./poll.js";

/** Opens a WebSocket and resolves with it once the handshake completes. */
export function connect(url, headers = {}) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(url, { headers });
    const timer = setTimeout(() => reject(new Error(`connect timed out: ${url}`)), 5000);
    ws.on("open", () => {
      clearTimeout(timer);
      resolve(ws);
    });
    ws.on("error", (err) => {
      clearTimeout(timer);
      reject(new Error(`connect failed: ${err.message}`));
    });
  });
}

/** Resolves true when the relay refuses the upgrade, false if it opens. */
export function refused(url, headers = {}, ms = 4000) {
  return new Promise((resolve) => {
    const ws = new WebSocket(url, { headers });
    let settled = false;
    const finish = (result) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      resolve(result);
    };
    const timer = setTimeout(() => finish(ws.readyState !== WebSocket.OPEN), ms);
    ws.on("open", () => {
      finish(false);
      ws.close();
    });
    ws.on("error", () => finish(true));
    ws.on("close", () => finish(ws.readyState !== WebSocket.OPEN));
  });
}

/**
 * Resolves true once `ws` is closing or closed, false if it is still open
 * after `ms`. Polling the state rather than waiting for the `close` event
 * keeps the check independent of how the local proxy finishes the closing
 * handshake.
 */
export async function closedWithin(ws, ms) {
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    if (ws.readyState === WebSocket.CLOSING || ws.readyState === WebSocket.CLOSED) {
      return true;
    }
    await wait(100);
  }
  return false;
}

/** Resolves with the first message for which `predicate` holds. */
export function waitForMessage(ws, predicate, ms, label) {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      ws.off("message", onMessage);
      reject(new Error(`timeout waiting for ${label}`));
    }, ms);
    function onMessage(data) {
      let msg;
      try {
        msg = JSON.parse(data.toString());
      } catch {
        return;
      }
      if (predicate(msg)) {
        clearTimeout(timer);
        ws.off("message", onMessage);
        resolve(msg);
      }
    }
    ws.on("message", onMessage);
  });
}

/** Sends `event` and resolves with its `OK`; throws if the relay refused it. */
export async function publish(ws, event, ms = 10_000) {
  ws.send(JSON.stringify(["EVENT", event]));
  const ok = await waitForMessage(
    ws,
    (msg) => msg[0] === "OK" && msg[1] === event.id,
    ms,
    `OK for kind ${event.kind}`,
  );
  if (ok[2] !== true) {
    throw new Error(`relay rejected kind ${event.kind}: ${ok[3]}`);
  }
  return ok;
}

/** Sends a REQ and resolves with the events replayed before EOSE. */
export async function query(ws, subId, filter, ms = 10_000) {
  const events = [];
  const done = waitForMessage(
    ws,
    (msg) => {
      if (msg[0] === "EVENT" && msg[1] === subId) events.push(msg[2]);
      return msg[0] === "EOSE" && msg[1] === subId;
    },
    ms,
    `EOSE ${subId}`,
  );
  ws.send(JSON.stringify(["REQ", subId, filter]));
  await done;
  return events;
}

/** Resolves when the relay answers `subId` with EOSE. */
export function waitForEose(ws, subId, ms = 5000) {
  return waitForMessage(ws, (msg) => msg[0] === "EOSE" && msg[1] === subId, ms, `EOSE for ${subId}`);
}

/** Resolves with the reason of the `CLOSED` the relay sends for `subId`. */
export function closedReason(ws, subId, ms = 5000) {
  return waitForMessage(ws, (msg) => msg[1] === subId, ms, `answer for ${subId}`).then((msg) => {
    if (msg[0] !== "CLOSED") throw new Error(`${subId}: expected CLOSED, got ${msg[0]}`);
    return msg[2];
  });
}
