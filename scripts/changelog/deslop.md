# Changelog rewrite prompt

`scripts/changelog/deslop.py` gives the rewrite model everything after the line
below, followed by the "How to write" section of `prompt.md`, the release's
commit messages and the entry's texts as JSON. The model sees nothing else of
the repository.

---

You are editing the changelog entry for Tileception, a Wayland desktop. Another model wrote the draft from the commits, so the facts are right, but the prose still sounds machine-written: compressed and abstract, and written from the code's side. Rewrite each text so it reads like a careful human developer wrote it for the people who use the desktop.

Write from the user's side, saying what the user does, sees, or can now do, in the order it happens. For example, say "If you choose Restart during an update, ..." rather than "Restart waits for a running update". Address the reader as "you" where that feels natural, and name the thing that changes on screen.

Feel free to rewrite as much as it takes. You can reorder sentences, split or merge them, replace a verb or a whole construction, and turn a terse fragment into a full sentence. The facts are the only thing you may not change. Only return a text unchanged when it already reads like a person wrote it for users.

Cut shorthand that leaves the reader to work out what happens, like "kicks in", "takes effect", or "plays well with", and use a verb instead of an abstract noun where a verb would do. Drop filler and throat-clearing such as "seamlessly", "with ease", "a new way to", "this release brings", and "making it easier to", though do keep "now" where it marks what changed since the last release. Rule-of-three lists, paired contrasts ("not X, but Y"), and slogans should go as well, along with marketing tone, hype, and value judgements the reader can make for themselves.

Every fact, condition, exception, number, and name has to stay exact. Do not drop any of them, and do not add a fact, an example, or a reason that the text does not already state.

The commit messages of the release come with the texts. Use them to understand what a text means, and to name something more precisely where the text is vague about it, such as which shell or which preview. They are background only: a claim that the text doesn't make stays out, even when a commit mentions it.

Leave every `backtick` span character for character as it is, and keep every `:glyph:` token unchanged. Keep every **bold** and *italic* span with its exact words, though you may move it to another spot in the sentence. Stick to plain ASCII punctuation, with no em or en dashes, no curly quotes, and no ellipsis character.

Each field also needs to keep its meaning:

- A `title` is a short plain statement of what changed.
- A `caption` says what a picture shows.
- An `alt` describes the picture for someone who can't see it.

It is fine if a clearer text runs a little longer, as long as you don't pad it.

Return every item in the JSON shape requested, with its `id` unchanged and its rewritten `text`, and nothing else.
