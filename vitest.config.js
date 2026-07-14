import { defineConfig } from 'vitest/config';

export default defineConfig({
  plugins: [
    {
      name: 'strip-import-query-params',
      enforce: 'pre',
      async resolveId(source, importer) {
        if (source.includes('?v=')) {
          const clean = source.split('?')[0];
          const resolved = await this.resolve(clean, importer, { skipSelf: true });
          return resolved || clean;
        }
      },
    },
  ],
  test: {
    environment: 'jsdom',
    globals: true,
    setupFiles: ['./static/__tests__/setup.js'],
    include: ['static/__tests__/**/*.test.js'],
    coverage: {
      provider: 'v8',
      reporter: ['text', 'lcov'],
      reportsDirectory: 'coverage',
      include: ['static/**/*.js'],
      exclude: [
        'static/__tests__/**',
        'static/**/*.bak',
        'static/styles.css',
      ],
    },
  },
});
