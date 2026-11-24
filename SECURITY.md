# Security

## Reporting a vulnerability

Please don't open a public issue for a security problem. Report it privately through
GitHub instead: on the repository's **Security** tab, choose **Report a
vulnerability**. You'll get a reply as soon as possible.

The reports most likely to matter are these:

- the live editor session (`isoline session`, `graph --live`, `isoline mcp`), which
  listens on a local named pipe or Unix socket and checks a per-user token;
- file paths in `.isoline` graphs (`image("…")`, exports), and anything that could
  read or write outside where the user intended;
- crashes or hangs caused by a crafted `.isoline` file or image.

## Supported versions

isoline is pre-1.0. Fixes go into `main` and the next release; there are no backports.
