/** Real Next.js fixture (K2): static export served by the RAPIDON
 * testserver under /next-real so it never collides with the older
 * structural /next simulation. No CDN: every chunk is a local file
 * in the export, served by tests/testserver/server.py. */
/** @type {import('next').NextConfig} */
module.exports = {
  output: 'export',
  basePath: '/next-real',
  trailingSlash: true,
  reactStrictMode: false,
};
