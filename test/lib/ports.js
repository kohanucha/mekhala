/**
 * Every port the suite uses, in one place. Scenarios that start a private
 * relay each get their own, so a relay left behind cannot answer for another.
 * `scripts/test.sh` frees the whole private range before and after a run.
 */
export const PORTS = {
  shared: 8787,
  maxConnections: 8788,
  perAddress: 8789,
  restart: 8790,
  idleSweep: 8791,
  eviction: 8792,
  infoCacheCap: 8793,
  infoCacheTtl: 8794,
  messageBudget: 8802,
  orphans: 8803,
  authModes: 8804,
  forgedIdentity: 8805,
  evictionOrder: 8806,
  infoCachePin: 8807,
  alarmWithoutIdleSweep: 8808,
  logLevel: 8809,
  infoSweepInterval: 8810,
  evictionSilentClient: 8811,
  addressReclaim: 8812,
  writeBudget: 8813,
  readBudget: 8814,
  messageLimit: 8815,
};
