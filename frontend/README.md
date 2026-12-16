# React + TypeScript + Vite

## Dependency installation

Use npm for `frontend/` with the Node.js version in [`.node-version`](../.node-version).
`package-lock.json` is the sole dependency lockfile for this project.
Install the locked dependencies before development, tests, and builds.

```sh
# Run from frontend/
npm ci
npm run dev
```

Use `npm install` for intentional dependency changes and commit the resulting
`package.json` and `package-lock.json` changes together. CI, release builds,
and the frontend Docker image use `npm ci`. The CI helper checks enforce
the single-lockfile policy before dependency installation. To run that check
locally from the repository root:

```sh
python3 -m unittest discover -s .github/scripts -p test_frontend_lockfile.py
```

## Mobile app download link

Both dashboard download buttons use `src/lib/mobile-app-link.ts`. Set the
build-time `VITE_MOBILE_APP_URL` to a provisioned HTTPS download URL to change both
destinations together. For local builds, place it in `frontend/.env.local` or
the build environment. Docker builds accept `--build-arg VITE_MOBILE_APP_URL=...`.
Changing a runtime container variable does not alter a built Vite bundle.

An unset or invalid override (including HTTP or native-scheme URLs) uses the
existing OneLink fallback. Store routing must be provisioned at the download
URL separately from the built-in login links; see
[the app-link runbook](../mobile/docs/APP_LINKS.md). Track the migration checks in [issue #2599](https://github.com/ChronoAIProject/NyxID/issues/2599).

This template provides a minimal setup to get React working in Vite with HMR and some ESLint rules.

Currently, two official plugins are available:

- [@vitejs/plugin-react](https://github.com/vitejs/vite-plugin-react/blob/main/packages/plugin-react) uses [Babel](https://babeljs.io/) (or [oxc](https://oxc.rs) when used in [rolldown-vite](https://vite.dev/guide/rolldown)) for Fast Refresh
- [@vitejs/plugin-react-swc](https://github.com/vitejs/vite-plugin-react/blob/main/packages/plugin-react-swc) uses [SWC](https://swc.rs/) for Fast Refresh

## React Compiler

The React Compiler is not enabled on this template because of its impact on dev & build performances. To add it, see [this documentation](https://react.dev/learn/react-compiler/installation).

## Expanding the ESLint configuration

If you are developing a production application, we recommend updating the configuration to enable type-aware lint rules:

```js
export default defineConfig([
  globalIgnores(['dist']),
  {
    files: ['**/*.{ts,tsx}'],
    extends: [
      // Other configs...

      // Remove tseslint.configs.recommended and replace with this
      tseslint.configs.recommendedTypeChecked,
      // Alternatively, use this for stricter rules
      tseslint.configs.strictTypeChecked,
      // Optionally, add this for stylistic rules
      tseslint.configs.stylisticTypeChecked,

      // Other configs...
    ],
    languageOptions: {
      parserOptions: {
        project: ['./tsconfig.node.json', './tsconfig.app.json'],
        tsconfigRootDir: import.meta.dirname,
      },
      // other options...
    },
  },
])
```

You can also install [eslint-plugin-react-x](https://github.com/Rel1cx/eslint-react/tree/main/packages/plugins/eslint-plugin-react-x) and [eslint-plugin-react-dom](https://github.com/Rel1cx/eslint-react/tree/main/packages/plugins/eslint-plugin-react-dom) for React-specific lint rules:

```js
// eslint.config.js
import reactX from 'eslint-plugin-react-x'
import reactDom from 'eslint-plugin-react-dom'

export default defineConfig([
  globalIgnores(['dist']),
  {
    files: ['**/*.{ts,tsx}'],
    extends: [
      // Other configs...
      // Enable lint rules for React
      reactX.configs['recommended-typescript'],
      // Enable lint rules for React DOM
      reactDom.configs.recommended,
    ],
    languageOptions: {
      parserOptions: {
        project: ['./tsconfig.node.json', './tsconfig.app.json'],
        tsconfigRootDir: import.meta.dirname,
      },
      // other options...
    },
  },
])
```


### Feature flag UI preview

Run `node scripts/feature-flag-preview.mjs` from `frontend/`, then open
http://127.0.0.1:4851/admin/feature-flags. This uses the actual admin page with
in-memory sample data, including groups, tags, sunset flags and actor-attributed
history. Changes reset when the preview stops. It does not connect to production.
Set `FLAG_PREVIEW_PORT` to use another frontend port (the sample API uses the next
port). Use the normal backend for persistence and authorization verification.

Run the feature flag component and query tests with:

```sh
npm test -- src/pages/admin-feature-flags.test.tsx src/hooks/use-admin-feature-flags.test.tsx src/components/admin/feature-flags/flag-history.test.tsx
```

Run the desktop and mobile browser regressions with
`npx playwright test --config playwright.feature-flags.config.ts`. This starts
its own Vite server on port 4861 and uses API fixtures.
