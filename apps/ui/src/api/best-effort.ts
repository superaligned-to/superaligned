export const bestEffort = <T>(reason: string, run: () => T, fallback: T): T => {
  try {
    return run();
  } catch (cause) {
    console.debug("best effort failed", reason, cause);

    return fallback;
  }
};
