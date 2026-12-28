# Next.js real fixture (K2)

Real Next.js **14.2.35** + React **18.3.1** app (pages router,
`getStaticProps` SSG, hydration, `<Link>` client navigation),
statically exported and served by `../server.py` under `/next-real`
from `../fixtures/next-real/`. No CDN at test time: every chunk in
the export is a local file.

Rebuild the export (network needed only for this step):

```bash
cd tests/testserver/next-fixture
npm install
NEXT_TELEMETRY_DISABLED=1 npm run build   # writes out/
cp -r out/. ../fixtures/next-real/
```

`basePath: '/next-real'` + `output: 'export'` + `trailingSlash`
in `next.config.js` keep the export self-contained under that
prefix and clear of the older structural `/next` simulation.

The React fixture (`../fixtures/react/`) vendors the official
React/ReactDOM 18.3.1 UMD production builds from this same
`node_modules` (MIT, licenses alongside), driven by `app.js`
(`React.createElement`, hooks, controlled input, pushState
routing, fetch) at `/react-real`.

Test: `python3 tests/testserver/test_react_next_real.py [driver]`
