# publicize

## USAGE
run `/publicize` in a private channel, no need to invite anyone. you just gotta be:
- a channel manager in the channel
- channel creator (if there are no managers)
- workspace/org owner or admin (finally a way for mobile!)

or add the admin user (whoever's token the bot runs on) to the private channel. if you're the cm, the creator, or in fire dept, it flips the channel public, tells you, and leaves. if not it just tells you and leaves

## who made dis?
[izie](https://izie.top) did

## setup
1. create the app from `manifest.json` and install it **org-wide** (the `admin.*` methods only work on an Enterprise Grid org install)
2. the installing user must be an org admin/owner. their user token (`xoxp-…`) is what flips the channel. bot tokens get `not_allowed_token_type`
3. set env vars:
   - `SLACK_APP_TOKEN`: app-level token (`xapp-…`, `connections:write`) for socket mode
   - `SLACK_ADMIN_TOKEN`: the admin's user token (`xoxp-…`)
   - `PUBLICIZE_CONTACT` (optional): user ID to mention when someone gets refused
   - `FIRE_DEPT_GROUP` (optional): user group ID whose members can publicize any channel by adding the admin user
   - `NEMO_API_URL` + `NEMO_API_KEY` (optional): `https://nemo.hackclub.com` and a `nemo_live_` key from nemo.hackclub.com/settings/keys (channel manager scope, needs reviewer approval). checked first; members who haven't opted in fall back to slack
4. `cargo run --release`

dry-run the permission check without converting anything: `cargo run -- check <channel_id> <user_id>`
