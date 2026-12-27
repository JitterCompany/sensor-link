# db-admin

Local-only web page for the demo-server database:

- list devices and firmware images
- set the sync interval, data rate and fan (`device_settings`)
- queue a command: Start, Stop, Reboot or Blink (`devices.command`)
- assign a firmware update (`devices.marked_for_update`)
- plot a device's `measurement_data`, with its power (VBUS × IBUS) and the
  periods it was online (`device_online_events`) shaded behind every chart
- list a device's `device_events`

| | |
|---|---|
| [db-admin.py](db-admin.py) | HTTP server + the SQL, stdlib only |
| [index.html](index.html) | the whole frontend, re-read per request, so edits need no restart |

## Running

It runs as the `db-admin` service of both compose stacks, in the image from
[../../deploy/db-admin/Dockerfile](../../deploy/db-admin/Dockerfile): Python
plus a psql client. Locally it comes up with the rest of the dev stack:

```sh
docker compose -f ../../dev/docker-compose.yml up -d
# http://localhost:8088
```

- This directory is mounted into the container. A page edit shows at the next
  load, a `db-admin.py` edit after
  `docker compose -f ../../dev/docker-compose.yml restart db-admin`.
- It logs the database, host and role it reached, or why it could not.

Notes:

- Published on the host's loopback only. The tool has no authentication of
  its own.
- Other pages in the same browser can reach localhost too, so it refuses
  requests whose `Host` is not a loopback name (DNS rebinding) and POSTs that
  are not JSON or carry an `Origin` other than the `Host` (cross-site
  requests). Any port is accepted, so a tunnel may use any local port.
- It connects as the database owner, so the only guard on a mistake is the
  confirmation dialog.
- SQL runs through `psql` over the Docker network. Queries return their rows
  as JSON (`json_agg`), so nothing parses psql's text output.
- No docker socket, runs as `nobody`.

| Env var | Default | |
|---|---|---|
| `BIND_ADDR` | `127.0.0.1` | listen address; the compose services set `0.0.0.0` |
| `PORT` | `8088` | HTTP port |
| `PGHOST`, `PGDATABASE`, `PGUSER`, `PGPASSWORD` | unset | the [psql connection](https://www.postgresql.org/docs/current/libpq-envars.html) |

## Running on the server

The deploy stack runs it with `db-admin` in `COMPOSE_PROFILES`, published on
the host's loopback (`127.0.0.1:$DB_ADMIN_PORT`, 8090). Nothing is exposed to
the internet, but the page has no login and acts as the database owner, so
anything that reaches the host's loopback can use it:

- every local account and process on the host,
- every SSH login that may forward ports, not only the stack's user.

That suits a host with one admin. On a shared host, restrict forwarding
(`AllowTcpForwarding`, `PermitOpen` in `sshd_config`).

Docker 28.3.3 or newer: older versions let hosts on the same network segment
reach ports published on `127.0.0.1`
([28.0.0](https://docs.docker.com/engine/release-notes/28/), and after a
firewalld reload until 28.3.3, CVE-2025-54388).

One-time setup. From `examples/demo-server` on your machine:

```sh
ssh demo@host mkdir -p db-admin
scp deploy/db-admin/Dockerfile tools/db-admin/{db-admin.py,index.html} demo@host:db-admin/
```

Then in the stack directory on the host, add db-admin to `COMPOSE_PROFILES`
in `.env` and run `docker compose up -d --build db-admin`.

- To update, copy the two files again. A new `index.html` shows at the next
  page load, a new `db-admin.py` after `docker compose restart db-admin`.

Then, from your machine:

```sh
ssh -N -L 8090:127.0.0.1:8090 demo@host
# open http://localhost:8090
```

Any free local port works in place of the first 8090.

## Using it

Tick devices in the devices table first. Every applier acts on that selection.

**Sync interval, data rate and fan.** Enter a whole number of seconds and press
**Apply sync interval**, pick a data rate and press **Apply data rate**, or
pick off or on and press **Apply fan**. The fan is the output on `IO_16` of
the SL23 connector.

- The sync interval must be 0 (always online) or 180 ... 14400 s (4 h), the
  same bounds as the `CHECK` on the column.
- A device without a `device_settings` row gets one. The column you did not
  set takes its column default, which matches the protocol default:
  `_1spm`, 900 s and fan off.
- No push is needed. The server hashes the stored settings at every sync and
  sends them when the hash differs from what the device reports.
- The *Settings* column shows *pending* until the device echoes the hash of
  the stored settings (`devices.config_confirmed`), then *applied*.

**Commands.** Pick one and press **Send command**. The server delivers it at
the device's next sync. The *Pending command* column shows it until then.

**Firmware.** Pick an image and press **Apply to N selected**. **Clear update**
sets `marked_for_update` back to `NULL`.

- Refused when a device's `device_type` differs from the image's.
- Refused when the `firmware.id` does not exist (the column has no foreign key).
- Ids must match `^[A-Za-z0-9._:-]{1,128}$` and are quoted before they reach
  SQL.

**Measurements.** Pick a device on the Measurements tab, or click its id in
the devices table.

- Four plots: board temperature (°C), VBUS and VSYS (V), IBUS (A), power
  (VBUS × IBUS, W).
- Click a plot's title to fold it. Folded plots stay folded in this browser.
- The range is the last 1, 3, 12 or 24 hours, or a calendar day or week. ◀ and
  ▶ step one period, **Now** returns to the current one.
- Ranges over an hour are averaged into time buckets on the server, to about
  4000 points. At most 20 000 rows are fetched.
- Channels without a value are `NULL`. The line breaks there.
- The chart is plain inline SVG, nothing is loaded off the network.

**Recent events.** The newest 200 events of the picked device.

## Endpoints

| | |
|---|---|
| `GET /` | the page |
| `GET /api/overview` | `{ devices: [...], firmware: [...], data_rates: [{ value, label }] }` |
| `GET /api/measurements?device_id=…&start=…&end=…` | samples from `start` up to `end` (ISO 8601 with zone, at most 8 days apart): `{ device_id, start, end, bucket_s, channels, truncated, rows: [{ ts, fs, …channels }] }`, oldest first, `ts` in epoch ms |
| `GET /api/online?device_id=…&start=…&end=…` | `{ device_id, initial, truncated, rows: [{ ts, online, graceful }] }`, oldest first; `initial` is the state at `start`, `null` when unknown |
| `GET /api/events?device_id=…` | `{ device_id, truncated, events: [{ ts, received_at, event, message }] }`, newest first |
| `POST /api/assign` | `{ device_ids: [...], firmware_id: "…" \| null }` → `{ updated: N }` |
| `POST /api/sync-interval` | `{ device_ids: [...], sync_interval_s: N }` → `{ updated: N }`, `N` is 0 or in `180 … 14400` |
| `POST /api/data-rate` | `{ device_ids: [...], data_rate: "_1spm" }` → `{ updated: N }` |
| `POST /api/fan` | `{ device_ids: [...], fan: "off" \| "on" }` → `{ updated: N }` |
| `POST /api/command` | `{ device_ids: [...], command: "Start" \| "Stop" \| "Reboot" \| "Blink" }` → `{ updated: N }` |
