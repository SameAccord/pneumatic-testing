# Wiki pages (staging copy)

These are the pages for the GitHub wiki of this repository. They live here until the wiki is
switched on, because a wiki's own git repository only exists after its first page is created on
GitHub.

Links between pages use the wiki's `[[Title|Page-name]]` form, so they work on the wiki, not in
this folder's file view.

## Moving them to the wiki

1. Switch on the wiki (Settings > General > Features > Wikis) and create any first page in the
   web UI. On a private repository the wiki needs a paid GitHub plan.
2. Copy the pages across:

```
git clone https://github.com/SameAccord/pneumatic-testing.wiki.git
cp wiki/*.md pneumatic-testing.wiki/
rm pneumatic-testing.wiki/README.md
cd pneumatic-testing.wiki
git add -A && git commit -m "Add the first wiki pages" && git push
```

The copy replaces the placeholder `Home.md` with the real one.
