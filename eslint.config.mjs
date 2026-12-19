import js from '@eslint/js';
import sonarjs from 'eslint-plugin-sonarjs';
import tseslint from 'typescript-eslint';
import reactHooks from 'eslint-plugin-react-hooks';
import testingLibrary from 'eslint-plugin-testing-library';
import globals from 'globals';

export default [
  {
    ignores: ['dist/', 'src-tauri/', 'node_modules/', 'anymatter_eval/', 'skills/', 'src/components/ui/**'],
  },
  js.configs.recommended,
  // Vendored shadcn/ui registry source stays verbatim upstream; the
  // opinionated house rule sets are scoped off it instead of patching
  // the vendored files.
  {
    ...sonarjs.configs.recommended,
    ignores: ['src/components/ui/**'],
  },
  // The type-aware rule sets must stay scoped to src: their rules need
  // the parser project service below, which only covers the files in
  // tsconfig's include — applying them elsewhere is a hard error.
  ...tseslint.configs.strictTypeChecked.map((config) => ({
    ...config,
    files: ['src/**/*.{ts,tsx}'],
    ignores: ['src/components/ui/**'],
  })),
  {
    files: ['src/**/*.{ts,tsx}'],
    languageOptions: {
      parser: tseslint.parser,
      globals: globals.browser,
      parserOptions: {
        projectService: true,
        tsconfigRootDir: import.meta.dirname,
      },
    },
  },
  {
    files: ['src/**/*.{ts,tsx}'],
    plugins: {
      'react-hooks': reactHooks,
    },
    rules: {
      ...reactHooks.configs.recommended.rules,
      'react-hooks/rules-of-hooks': 'error',
      'react-hooks/exhaustive-deps': 'error',
    },
  },
  {
    ...testingLibrary.configs['flat/react'],
    files: ['src/**/*.test.{ts,tsx}', 'src/testing/**'],
  },
];
