// Runs the integration suite against the relay named on the command line
// (see lib/env.js). `shared` tests use that relay; `private` tests start
// their own `wrangler dev` (lib/relay.js) and run only against a local one.

import { isLocal } from "./lib/env.js";

import * as conformance from "./suites/shared/conformance.test.js";
import * as deletion from "./suites/shared/deletion.test.js";
import * as filters from "./suites/shared/filters.test.js";
import * as http from "./suites/shared/http.test.js";
import * as infoEvents from "./suites/shared/info-events.test.js";
import * as nwcFlow from "./suites/shared/nwc-flow.test.js";
import * as subscriptions from "./suites/shared/subscriptions.test.js";
import * as validation from "./suites/shared/validation.test.js";
import * as websocket from "./suites/shared/websocket.test.js";

import * as admission from "./suites/private/admission.test.js";
import * as authModes from "./suites/private/auth-modes.test.js";
import * as budget from "./suites/private/budget.test.js";
import * as infoCache from "./suites/private/info-cache.test.js";
import * as logging from "./suites/private/logging.test.js";
import * as persistence from "./suites/private/persistence.test.js";
import * as sweeps from "./suites/private/sweeps.test.js";

/** Shared tests, in the order they run. Some leave state others build on. */
const SHARED = [
  websocket.testWebSocketMessageDelivery,
  websocket.testCloseIsAnswered,
  infoEvents.testInfoEventRetrieval,
  infoEvents.testAppAliasInfoNotReplayed,
  http.testAuth,
  http.testAuthHeaders,
  http.testNip11,
  nwcFlow.testRelay,
  filters.testNip01EdgeCases,
  subscriptions.testCloseNonExistentSub,
  nwcFlow.testStrictValidation,
  nwcFlow.testNwcFlow,
  nwcFlow.testMultiClientIsolation,
  infoEvents.testInfoEventCaching,
  nwcFlow.testRealisticNwcFlow,
  deletion.testNip09Deletion,
  deletion.testNip09KTagDeletion,
  deletion.testNip09BlanketDeletion,
  deletion.testNip09UnauthorizedDeletion,
  subscriptions.testReplaceSubscription,
  validation.testTimestampValidation,
  nwcFlow.testEdgeCases,
  subscriptions.testDuplicateEventPublish,
  subscriptions.testSubscriptionBeyondOneStorageBatch,
  subscriptions.testRefusedReqShapes,
  nwcFlow.testRealisticPaymentFlow,
  conformance.runSdkConformance,
  nwcFlow.testMultiConnectionRouting,
  validation.testProtocolErrors,
  validation.testLimitEnforcement,
  infoEvents.testKind13194OK,
  infoEvents.testInfoEventNotRolledBack,
  validation.testMalformedEventProducesOK,
  validation.testOversizedInfoEventRejected,
  validation.testTagsKeptAsSigned,
  filters.testFilterMatching,
  filters.testSinceUntilExclude,
  filters.testFilterMatchingAdvanced,
  filters.testMixedValidInvalidFilters,
  filters.testFilterLimit,
  http.testCorsAndHeaders,
];

/** Tests that start their own relay: local runs only. */
const PRIVATE = [
  admission.testMaxConnections,
  admission.testPerAddressLimits,
  admission.testFullAddressClosesItsIdleConnection,
  sweeps.testIdleConnectionSweep,
  admission.testConnectionEviction,
  admission.testSilentClientFreesItsSlot,
  admission.testEvictionPicksTheLongestIdle,
  admission.testIdentityHeadersCannotBeForged,
  budget.testMessageBudget,
  budget.testDailyWriteBudget,
  budget.testDailyReadBudget,
  budget.testMessageLimitFollowsSubscriptions,
  sweeps.testOrphanedConnectionCleanup,
  sweeps.testAlarmRunsWithoutIdleSweep,
  authModes.testAuthModes,
  persistence.testRestartPersistence,
  infoCache.testInfoCacheCap,
  infoCache.testInfoCacheCapAcrossPages,
  infoCache.testInfoCacheExpiry,
  infoCache.testInfoSweepWaitsForItsInterval,
  infoCache.testInfoCachePinsLiveWallet,
  logging.testInfoLogsOffByDefault,
];

async function runAll() {
  const tests = isLocal ? [...SHARED, ...PRIVATE] : SHARED;
  if (!isLocal) {
    console.log(`Skipping ${PRIVATE.length} private-relay tests (remote run: they start a local wrangler).`);
  }
  for (const test of tests) {
    const started = Date.now();
    try {
      await test();
    } catch (err) {
      console.error(`\n❌ Test failed: ${test.name}: ${err.message}`);
      process.exit(1);
    }
    console.log(`⏱  ${test.name} ${((Date.now() - started) / 1000).toFixed(1)}s`);
  }
  console.log("\nAll tests passed successfully! 🚀");
  process.exit(0);
}

runAll();
