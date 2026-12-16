import { defineConfig } from 'vitest/config';

export default defineConfig({
  test: {
    globals: true,
    environment: 'node',
    testTimeout: 120000,
    hookTimeout: 300000,
    pool: 'forks',
    // Vitest 4 replaced poolOptions.forks.singleFork with these two.
    maxWorkers: 1,
    isolate: false,
    include: ['src/**/*.{test,spec}.{js,mjs,cjs,ts,mts,cts}'],
    exclude: ['node_modules', 'dist'],
    reporters: ['verbose'],
    retry: 0,
    sequence: {
      shuffle: false,
    },
  },
});
