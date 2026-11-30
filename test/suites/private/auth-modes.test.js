import { HTTP_URL, baseURL, httpProtocol, relaySecret } from "../../lib/env.js";
import { refused } from "../../lib/relay.js";
import { PORTS } from "../../lib/ports.js";

/**
 * With no AUTH_RELAY_SECRET the relay is public at the root path, and the
 * operator sees that in the log in case the secret was meant to be set.
 */
export async function testAuthModes() {
  console.log("\n--- Testing a relay with no secret ---");
  const { withRelay, connect, wait } = await import("../../lib/relay.js");
  const port = PORTS.authModes;
  const nip11 = { headers: { Accept: "application/nostr+json" } };

  await withRelay({ port, secret: null }, async ({ httpURL, wsURL, log }) => {
    const response = await fetch(httpURL, nip11);
    if (response.status !== 200) {
      throw new Error(`public relay answered NIP-11 with ${response.status}, expected 200`);
    }
    const ws = await connect(wsURL);
    ws.close();
    // wrangler forwards the Worker's console output on its own schedule, so
    // the line can arrive after the response: wait for it, with a deadline.
    const warning = "public relay: AUTH_RELAY_SECRET is not set";
    const deadline = Date.now() + 10_000;
    while (!log().includes(warning) && Date.now() < deadline) {
      await wait(250);
    }
    if (!log().includes(warning)) {
      throw new Error("public relay did not log that it is public");
    }
    console.log("✅ No secret: the root path serves NIP-11 and WebSockets, and says it is public.");
  });
}
