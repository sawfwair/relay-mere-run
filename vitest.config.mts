import { cloudflareTest } from '@cloudflare/vitest-plugin';
import { defineConfig } from 'vitest/config';

export default defineConfig({
  plugins: [
    cloudflareTest({
      main: './src/index.ts',
      wrangler: {
        // wrangler.test.toml mirrors wrangler.toml but with WEBHOOK_SIGNING_SECRET
        // as a plain var (miniflare can't resolve a Secrets Store binding locally).
        configPath: './wrangler.test.toml',
      },
    }),
  ],
  test: {
    include: ['test/**/*.test.ts'],
    // A closing agent socket logs "Agent ... disconnected" after its test has ended. Since
    // Vitest 4, a console message still in flight when a test file shuts down fails the whole
    // run. Ignore only that; every other unhandled error still fails.
    onUnhandledError: (error) =>
      !(error.name === 'EnvironmentTeardownError' && error.message.includes('"onUserConsoleLog" was pending')),
    coverage: {
      provider: 'istanbul',
      reporter: ['text', 'json-summary', 'lcov'],
      reportsDirectory: './coverage',
      include: ['src/**/*.ts'],
      exclude: ['src/types.ts'],
      thresholds: {
        statements: 80,
        branches: 69,
        functions: 89,
        lines: 82,
      },
    },
  },
});
