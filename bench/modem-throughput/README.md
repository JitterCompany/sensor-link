# Modem throughput bench

How much HTTP and MQTT data can an LTE modem on a UART send, when no firmware
structure is in the way? This is a stand-alone firmware that only does that, and a
test server that counts what arrives.

| Folder | What |
|---|---|
| `firmware/` | The bench firmware, for an STM32L4R7 with a Quectel EG91x on USART3 |
| `server/` | The test server: raw TCP, HTTP and MQTT, each also over TLS |
| `protocol/` | The clients both sides are tested with. `no_std`, runs on any byte stream |
| `scripts/report.py` | Makes a table of a log |

## What it measures

Each run sends for 30 s. The list is done three times.

| Runs | Path |
|---|---|
| `raw-*`, `http-*`, `mqtt0-*`, `mqtt1-*` | PPP, with the TCP stack in the firmware |
| `https-*`, `mqtts*`, `raw-tls` | The same, with TLS 1.3 in the firmware |
| `tcp-*` | The TCP and TLS stack in the modem, through a transparent connection |
| `at-*` | The HTTP and MQTT clients in the modem, through AT commands |

`mqtt1-4k-w16` is QoS 1 with 4 KB payloads and at most 16 messages in flight.

`raw-*` is the ceiling: no protocol on top, only TCP. If `line` is far below 100% there,
the UART is not the limit. Look at the signal and at the CPU load before you read the
other results.

## What it leaves out on purpose

- No certificate check. The data is a fixed pattern.
- No reconnect. A run that fails is reported and the next one starts.
- No sleep. The modem and the CPU stay on.

## Run it

1. Start the server on a machine that the modem can reach. It has no login, so open its
   ports only for the time of the test, and stop it with `timeout` or by hand.

   ```sh
   cargo run --release -p modem-throughput-server -- --listen 0.0.0.0 | tee server.log
   ```

   Ports: 5001 raw, 5002 raw over TLS, 8080 HTTP, 8443 HTTPS, 1883 MQTT, 8883 MQTTS.

2. Flash and log. This needs a J-Link.

   ```sh
   cd firmware
   MODEM_SERVER=<host> MODEM_APN=<apn> ./run.sh ../device.log 5400
   ```

3. Make the table.

   ```sh
   scripts/report.py device.log --server server.log
   ```

A full list takes about 65 minutes and can use 350 MB of mobile data.

| Variable | Default | |
|---|---|---|
| `MODEM_SERVER` | none | Host name or IPv4 address. Without it only PPP is started |
| `MODEM_APN` | the stored one | |
| `MODEM_RUN_SECS` | 30 | Length of a run |
| `MODEM_ROUNDS` | 3 | |
| `MODEM_ONLY` | all | Only the runs whose name starts with one of these, such as `http,mqtt1` |
| `MODEM_MAX_BAUD` | 1000000 | |

These are read at build time.

## First results

EG915N at 1000000 baud on LTE Cat 1 bis, good signal (RSRP -80 dBm). One run of 4 to 16 s
per line, so read these as an indication. The server counted the same bytes in each run.

| Upload | kB/s |
|---|---:|
| Raw TCP over PPP, send buffer of 16 KB or more | 87 |
| The same with TLS | 85 |
| HTTP, one long request | 86 |
| HTTP, a request per 100 / 10 / 1 KB | 81 / 51 / 11 |
| MQTT QoS 0, 4 KB messages | 85 |
| MQTT QoS 1, 16 KB messages, 4 in flight | 78 |
| MQTT QoS 1, 1 KB messages, 64 / 16 / 4 / 1 in flight | 75 / 58 / 32 / 11 |
| HTTPS, one long request over the TLS stack in the modem | 90 |
| MQTT client in the modem, 1 KB messages, 1 or 5 in flight | 9 |
| MQTT client in the modem, 4 KB messages | 28 |

What limits it:

- With enough data in flight, the modem does. The UART never waits for the firmware: 90%
  of the time it sends, and 10% the modem holds it with CTS. At 921600 baud the split is
  the same.
- With little data in flight, the round trip of about 90 ms does.
- The MQTT client in the modem takes one message per round trip, whatever is in flight.

## The result lines

```
RUN name=mqtt1-1k-w16 round=1 bytes=... secs=... kBps=... line=... cpu=... bad=0 ...
```

- `bytes` is payload that the other side confirmed, so not what was only sent.
- `kBps` is 1000 bytes per second, over the time until the last confirmation.
- `line` is how much of the time the busiest UART direction was in use, in percent.
- `cpu` counts interrupt handlers as idle.
- `uart_tx` divided by `bytes` shows the overhead: headers, PPP escapes, TLS and what TCP
  sent again. Below 1 the run is invalid, and `report.py` says so.
- Signal strength is only read before and after all PPP runs. AT commands do not work
  while PPP is up.

## Good to know

- The network runner of `embassy-net` must not share a task with the sockets. Each look at
  a socket wakes the runner, so together they never sleep.
- Encrypting a 16 KB TLS record takes about 60 ms at 80 MHz. The UART is fed from an
  interrupt, because it stood still for that time otherwise: 68 kB/s instead of 85.
- The first connection of the modem's own stack after PPP is refused with `NO CARRIER`. The
  cause is not known. So `tcp-raw` fails in the first round.
- The MQTT client in an EG915N starts with MQTT 3.1. The firmware sets 3.1.1.
- An EG915N says `OK` to `AT+IPR=1000000` at once but uses the new rate only 1.6 s later.
- `AT+QSSLOPEN` answers `OK` before there is a connection. Only `CONNECT` is one.
- `flush` on a TCP socket of `embassy-net` waits for the acknowledgement. Per message
  that costs a round trip, so the firmware does not use it.
- `embedded-tls` fills its whole write buffer in one record. With more than 16 KB + 128
  bytes, the server ends the connection.
- PPP is `ppproto` 0.2.1. It can lose the frame after a damaged one. `rx_errors` says
  whether there were any.
