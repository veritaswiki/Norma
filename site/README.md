# norma.wiki

`public/index.html` is the entire site. Serve `public/` on localhost or HTTPS to test clipboard access. No build, Worker code, storage bindings or client configuration required. The SVG demo simulates the three observations locally. The recording and social image use jsDelivr URLs pinned to the release tag.

For a release, update the version, digest, download links, media and platform requirements together. Compare the copied command with both READMEs and the release notes. Test both languages, all three demo states, video playback and each copy button on desktop and touch screens.

Production uses Workers Static Assets. Before an approved deployment, confirm both custom domains still point to `norma-wiki-site` in the intended account. From this directory, run `npx wrangler deploy --dry-run` before `npx wrangler deploy`. Do not accept prompts to replace another service or DNS record.
