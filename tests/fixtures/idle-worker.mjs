// A worker that only waits for its Hub to let go.
process.on("disconnect", () => process.exit(0));
process.on("message", () => {});
