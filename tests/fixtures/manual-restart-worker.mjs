// Real Gateway, Hub transport and scheduler with a synthetic adapter boundary.
import { register } from "tsx/esm/api";
register();
const { runGatewayWorker } = await import("../../src/gateway/worker.ts");
const { Bridge } = await import("../../src/runtime/bridge.ts");
const { CronScheduler } = await import("../../src/runtime/cron-scheduler.ts");
const { GatewayTransport } = await import("../../src/gateway/transport.ts");

let nativeWork = false, holdCancel = false, holdExit = false, dropCancelReceipt = false;
let releaseCancel, releaseExit;
const originalSend = process.send.bind(process);
process.send = (message, ...args) => {
  if (dropCancelReceipt && message.type === "restart.manual.result" && message.phase === "cancelled") {
    dropCancelReceipt = false;
    const callback = args.at(-1);
    if (typeof callback === "function") callback(null);
    return true;
  }
  return originalSend(message, ...args);
};
process.on("message", ({ type }) => {
  if (type === "fixture.block") nativeWork = true;
  else if (type === "fixture.unblock") nativeWork = false;
  else if (type === "fixture.hold-cancel") holdCancel = true;
  else if (type === "fixture.release-cancel") { holdCancel = false; releaseCancel?.(); }
  else if (type === "fixture.hold-exit") holdExit = true;
  else if (type === "fixture.release-exit") { holdExit = false; releaseExit?.(); }
  else if (type === "fixture.drop-cancel") dropCancelReceipt = true;
  else return;
  process.send({ type });
});
Bridge.prototype.hasPendingNativeWork = () => nativeWork;
Bridge.prototype.handleAuthorizedMessage = async input => {
  process.send({ type: "fixture.executed", messageId: input.taskInputMessageId });
  return { text: "Synthetic reply" };
};
const resume = CronScheduler.prototype.resumeAdmission;
CronScheduler.prototype.resumeAdmission = async function () {
  const restoring = resume.call(this);
  if (holdCancel) {
    process.send({ type: "fixture.resuming" });
    await new Promise(resolve => { releaseCancel = resolve; });
  }
  await restoring;
};
const stop = CronScheduler.prototype.stop;
CronScheduler.prototype.stop = async function () {
  if (holdExit) {
    process.send({ type: "fixture.retiring" });
    await new Promise(resolve => { releaseExit = resolve; });
  }
  await stop.call(this);
};
const connect = GatewayTransport.prototype.connect;
GatewayTransport.prototype.connect = async function () {
  const boot = this.onBoot;
  this.onBoot = async () => { await boot?.(); process.send({ type: "fixture.ready" }); };
  return connect.call(this);
};
await runGatewayWorker(process.argv.slice(2).slice(1));
