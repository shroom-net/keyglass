# Clock Widget

`v2.2.1` · **Core Built-In** · Sandboxed Lua (runs on keyboard)

![Clock Widget preview](preview.png)

Sleek clock for the top bar. Choose a classic digital time with AM/PM and the date, or a minimalist analog face: thin tick marks around a rounded rectangle that fills the tile, white hour and minute hands and an orange seconds hand, with no numerals. Or pick a round vintage Roman numeral dial with a railway minute track and diamond-tipped hands, either light (white dial, black bezel) or dark (ivory lines on the tile).

Keyglass sets the keyboard’s clock and time zone when it connects and refreshes them while connected. The clock keeps running in that zone, including daylight saving changes, after the computer disconnects. After a power loss, reconnect to Keyglass if the keyboard’s clock needs to be set again.

## Settings

- **Clock Style** (`style`: `digital`, `analog`, `roman_light` or `roman_dark`, default `digital`)
- **24-Hour Clock (digital only)** (`use_24h`, boolean). Shown only when Clock Style is digital, in hosts that support `visible_when`

## Runtime & Permissions

- **Sandboxed Lua 5.4 only** — runs directly on the keyboard with a 150 ms execution watchdog and no shell or filesystem write access.

## Installing & Customizing

- Ships built into **Keyglass Studio**. Toggle it under **Manage Modules**, or click **Fork to Local** to create an editable copy in the local module library.
