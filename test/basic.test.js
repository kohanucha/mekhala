import { HTTP_URL, baseURL, httpProtocol, relaySecret } from "./env.js";
import { refused } from "./relay-harness.js";
import { PORTS } from "./lib/ports.js";

export async function testAuth() {
  if (
    !relaySecret ||
    (relaySecret === "test-secret" && baseURL === "localhost:8787")
  ) {
    if (relaySecret === "") {
      console.log("Skipping Authentication tests (Public Relay mode)...");
      return;
    }
  }

  console.log("Testing Authentication (Unauthorized access)...");
  const rootURL = `${httpProtocol}${baseURL}/`;
  const response = await fetch(rootURL);
  if (response.status !== 404) {
    throw new Error(
      "Auth failed: Root path should return 404, but got " + response.status,
    );
  }

  const wrongURL = `${httpProtocol}${baseURL}/wrong-secret`;
  const responseWrong = await fetch(wrongURL);
  if (responseWrong.status !== 404) {
    throw new Error(
      "Auth failed: Wrong secret path should return 404, but got " +
        responseWrong.status,
    );
  }
  console.log("✅ Authentication rejection passed.");

  // The secret is checked before the upgrade, so a WebSocket gets no further
  // than a plain request does.
  const wsProtocol = httpProtocol === "https://" ? "wss://" : "ws://";
  for (const path of ["", "wrong-secret"]) {
    if (!(await refused(`${wsProtocol}${baseURL}/${path}`))) {
      throw new Error(`Auth failed: a WebSocket to /${path} was accepted without the secret`);
    }
  }
  console.log("✅ WebSocket upgrade without the secret refused.");

  // CORS preflight carries no secret, and answering it reveals nothing.
  const preflight = await fetch(rootURL, { method: "OPTIONS" });
  if (preflight.status !== 200) {
    throw new Error(`OPTIONS without the secret answered ${preflight.status}, expected 200`);
  }
  console.log("✅ CORS preflight answered without the secret.");
}

export async function testNip11() {
  console.log("Testing NIP-11 (Relay Information)...");
  const response = await fetch(HTTP_URL, {
    headers: { Accept: "application/nostr+json" },
  });
  let data;
  try {
    const clonedResponse = response.clone();
    data = await clonedResponse.json();
  } catch (e) {
    const text = await response.text();
    console.error(
      `Failed to parse JSON. Status: ${response.status}. Body: ${text}`,
    );
    throw e;
  }
  if (!data.supported_nips.includes(47)) {
    throw new Error("NIP-11 failed: " + JSON.stringify(data));
  }
  if (!data.description || !data.description.includes("Wallet-auth")) {
    throw new Error(
      "NIP-11 description must state that wallet-auth discovery is not supported: " +
        JSON.stringify(data),
    );
  }
  if (!data.limitation || typeof data.limitation.max_subscriptions !== "number") {
    throw new Error(
      "NIP-11 limitation must publish the enforced ceilings: " + JSON.stringify(data),
    );
  }
  console.log("✅ NIP-11 JSON metadata passed.");

  console.log("Testing NIP-11 (Plain HTTP fallback compatibility)...");
  const responsePlain = await fetch(HTTP_URL);
  if (responsePlain.status !== 200) {
    throw new Error(
      "Plain HTTP fallback should now return 200, but got: " +
        responsePlain.status,
    );
  }
  console.log("✅ NIP-11 Plain HTTP fallback compatibility passed.");
}

export async function testCorsAndHeaders() {
  console.log("\n--- Testing CORS and Response Headers ---");

  const response = await fetch(HTTP_URL, {
    headers: { Accept: "application/nostr+json" },
  });

  const contentType = response.headers.get("content-type");
  if (!contentType || !contentType.includes("application/nostr+json")) {
    throw new Error(`Expected Content-Type 'application/nostr+json', got: '${contentType}'`);
  }
  console.log("✅ NIP-11 Content-Type is application/nostr+json.");

  const corsOrigin = response.headers.get("access-control-allow-origin");
  if (!corsOrigin || corsOrigin !== "*") {
    throw new Error(`Expected Access-Control-Allow-Origin '*', got: '${corsOrigin}'`);
  }
  console.log("✅ CORS headers present on NIP-11 response.");

  const secHeaders = ["strict-transport-security", "x-content-type-options", "content-security-policy"];
  for (const header of secHeaders) {
    const val = response.headers.get(header);
    if (!val) {
      throw new Error(`Missing security header: ${header}`);
    }
  }
  console.log("✅ Security headers present on NIP-11 response.");
}

export async function testAuthHeaders() {
  console.log("\n--- Testing Security Headers on Auth Rejection ---");

  if (!relaySecret || relaySecret === "") {
    console.log("Skipping Auth Headers test (Public Relay mode)...");
    return;
  }

  const wrongURL = `${httpProtocol}${baseURL}/wrong-secret`;
  const response = await fetch(wrongURL);

  if (response.status !== 404) {
    throw new Error(`Expected 404 for wrong secret, got ${response.status}`);
  }

  const secHeaders = ["strict-transport-security", "x-content-type-options", "content-security-policy"];
  for (const header of secHeaders) {
    const val = response.headers.get(header);
    if (!val) {
      throw new Error(`Missing security header on auth rejection: ${header}`);
    }
  }
  console.log("✅ Security headers present on 404 auth rejection.");
}

/**
 * With no AUTH_RELAY_SECRET the relay is public at the root path, and the
 * operator sees that in the log in case the secret was meant to be set.
 */
export async function testAuthModes() {
  console.log("\n--- Testing a relay with no secret ---");
  const { withRelay, connect, wait } = await import("./relay-harness.js");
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
