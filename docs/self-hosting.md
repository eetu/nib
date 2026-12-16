# Self-hosting nib

`ghcr.io/eetu/nib` (linux/arm64) serves the editor, the files and MCP on port 3009, with changes
synced live between them. It keeps its SQLite database and every user's folder under `/data`, so
mount a volume there.

## Sign-in

Users sign in through OpenID Connect. Set all four `OIDC_` variables, because with any of them
missing nobody can sign in.

| Variable | Purpose |
| --- | --- |
| `SESSION_KEY` | required; 128 hex characters, from `openssl rand -hex 64` |
| `OIDC_ISSUER`, `OIDC_CLIENT_ID`, `OIDC_CLIENT_SECRET`, `OIDC_REDIRECT_URL` | the OpenID Connect client |
| `NIB_FILES` | the users' folders; `files/` beside the database by default |
| `NIB_FONT_DIR` | extra fonts for outlining and rendering text, besides Liberation and DejaVu |

## Connecting a model

Each user gets a folder and a bearer token, which is in Settings. The token goes in the MCP client:

```sh
claude mcp add --transport http nib https://nib.example.com/mcp --header "Authorization: Bearer <token>"
```
