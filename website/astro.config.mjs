import path from 'node:path';
import sharp from 'sharp';
import { defineConfig } from 'astro/config';
import sitemap from '@astrojs/sitemap';
import icon from 'astro-icon';
import tailwindcss from '@tailwindcss/vite';

const DEV_SCREEN_RE = /^\/screens\/([a-z0-9-]+)-(\d+)\.webp$/i;
const PUBLIC_SCREENS_DIR = path.resolve(import.meta.dirname, 'public', 'screens');

function serveDevResponsiveScreens() {
  const cache = new Map();
  return {
    name: 'janusly-dev-responsive-screens',
    configureServer(server) {
      server.middlewares.use(async (req, res, next) => {
        const urlPath = (req.url || '').split('?')[0];
        const match = DEV_SCREEN_RE.exec(urlPath);
        if (!match) return next();

        const [, stem, widthStr] = match;
        const width = Number(widthStr);
        if (!Number.isFinite(width) || width < 100 || width > 2880) return next();

        try {
          let buf = cache.get(urlPath);
          if (!buf) {
            const src = path.join(PUBLIC_SCREENS_DIR, `${stem}.jpg`);
            buf = await sharp(src)
              .resize({ width, withoutEnlargement: true })
              .webp({ quality: 82, effort: 4 })
              .toBuffer();
            cache.set(urlPath, buf);
          }
          res.statusCode = 200;
          res.setHeader('Content-Type', 'image/webp');
          res.setHeader('Cache-Control', 'public, max-age=3600');
          res.end(buf);
        } catch {
          next();
        }
      });
    },
  };
}

export default defineConfig({
  site: 'https://janusly.app',
  trailingSlash: 'never',
  prerenderConflictBehavior: 'error',
  i18n: {
    locales: ['en', 'es'],
    defaultLocale: 'en',
    routing: {
      prefixDefaultLocale: false,
      redirectToDefaultLocale: false,
    },
  },
  integrations: [
    sitemap({
      filter: (page) => !page.includes('/_'),
    }),
    icon({
      include: {
        lucide: ['*'],
      },
    }),
  ],
  vite: {
    plugins: [tailwindcss(), serveDevResponsiveScreens()],
  },
  build: {
    format: 'file',
    inlineStylesheets: 'auto',
    assets: 'static',
  },
});
