export function loadConfig(env) {
  return {
    name: env.APP_NAME || "mixed-app",
    retries: Number(env.RETRIES || "3"),
    timeoutMs: Number(env.TIMEOUT_MS || "5000"),
  };
}

export function shouldRetry(status) {
  return status >= 500;
}
