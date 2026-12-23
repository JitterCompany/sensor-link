# Modem throughput bench

How much HTTP and MQTT data can an LTE modem on a UART send, when no firmware
structure is in the way? This is a stand-alone firmware that only does that, and a
test server that counts what arrives.

| Folder | What |
|---|---|
| `firmware/` | The bench firmware, for an STM32L4R7 with a Quectel EG91x or EC2x on USART3 |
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
   MODEM_SERVER=<host> MODEM_APN=<apn> ./run.sh ../device.log 6600
   ```

3. Make the table.

   ```sh
   scripts/report.py device.log --server server.log
   ```

A full list takes about 80 minutes. With an EG915N it uses about 240 MB of mobile data, and
with an EC21 at `MODEM_RUN_SECS=10` about 160 MB in 33 minutes.

| Variable | Default | |
|---|---|---|
| `MODEM_SERVER` | none | Host name or IPv4 address. Without it only PPP is started |
| `MODEM_APN` | the stored one | |
| `MODEM_RUN_SECS` | 30 | Length of a run |
| `MODEM_ROUNDS` | 3 | |
| `MODEM_ONLY` | all | Only the runs whose name starts with one of these, such as `http,mqtt1` |
| `MODEM_MAX_BAUD` | 3000000 | The modem goes to the fastest rate up to this one that it supports |

These are read at build time.

## Results

Median of three runs, in kB/s. The server counted the same bytes in each run that did not
fail, all with the right content. All on LTE, RSRP -78 to -98 dBm.

| | EG915N | EC21 |
|---|---|---|
| UART | 1000000 baud | 3000000 baud |
| CPU clock | 80 MHz | 72 MHz |
| Length of a run | 30 s | 10 s |

Over PPP, with the TCP stack in the firmware:

| Upload | EG915N | EG915N, TLS | EC21 | EC21, TLS |
|---|---:|---:|---:|---:|
| Raw TCP, send buffer of 64 KB | | | 285 | 187 |
| Raw TCP, send buffer of 32 / 16 / 8 / 4 KB | 87 / 87 / 66 / 38 | 86 (32 KB) | 278 / 146 / 72 / 40 | |
| HTTP, one long request | 87 | 86 | 284 | 183 |
| HTTP, a request per 100 / 10 / 1 KB | 81 / 50 / 11 | 74 / 41 / 11 | 230 / 84 / 12 | 133 / 57 / 10 |
| MQTT QoS 0, 4 KB messages | 86 | 86 | 272 | 182 |
| MQTT QoS 1, 16 KB messages, 4 in flight | 79 | | 205 | |
| MQTT QoS 1, 4 KB messages, 16 in flight | 78 | 85 | 202 | 172 |
| MQTT QoS 1, 1 KB messages, 16 in flight | 59 | 82 | 110 | 96 |
| MQTT QoS 1, 1 KB messages, 64 / 4 / 1 in flight | 76 / 32 / 11 | | 200 / 34 / 12 | |

Download is 84 kB/s on the EG915N and 280 kB/s on the EC21, raw and over HTTP.

With the stack in the modem:

| Upload | EG915N | EG915N, TLS | EC21 | EC21, TLS |
|---|---:|---:|---:|---:|
| HTTP, one long request, transparent connection | 67 | 96 | 54 (*) | 57 (*) |
| MQTT QoS 1, 4 KB, 16 in flight, transparent connection | 51 (*) | 68 | 40 (*) | 42 |
| HTTP client in the modem, a request per 100 KB | 78 | | 60 | 59 |
| HTTP client in the modem, a request per 10 KB | 28 | | 11 | |
| MQTT client in the modem, 1 KB, 1 in flight | 9 | | 13 | 13 |
| MQTT client in the modem, 1 KB, 5 in flight | 9 | | 35 | 50 |
| MQTT client in the modem, 1.5 KB / 2 KB, 1 in flight | | | | 6 / 9 |
| MQTT client in the modem, 4 KB messages (**) | 28 | | fails | fails |

(*) Lost data or stood still at least once. An empty cell is not measured.

(**) Out of specification for the EC21, and so are the 2 KB messages. Its manual allows at most
1500 bytes per message and 5 messages in flight (Quectel EC2x/EG2x/EG9x/EM05 MQTT Application
Note V1.3, `AT+QMTPUBEX` and `AT+QMTPUB`). That manual does not cover the EG915N, and we did
not find the limit of the EG915N. With PPP the limit does not apply: the MQTT client is in the
firmware.

These tables are from before a fix in the executor of the firmware: a task that another
task woke could sleep until the next interrupt. On the EC21, some runs over PPP were repeated
with and without the fix, right after each other. Median of three runs of 10 s:

| | kB/s without / with the fix | CPU without / with the fix |
|---|---:|---:|
| `raw-4k` | 47 / 51 | 4% / 4% |
| `raw-64k` | 272 / 272 | 21% / 21% |
| `https-stream` | 179 / 188 | 89% / 93% |
| `mqtt1-1k-w1` | 12.9 / 13.6 | 1% / 1% |
| `mqtt1-1k-w16` | 116 / 120 | 9% / 9% |
| `mqtts1-4k-w16` | 171 / 179 | 89% / 92% |

So on an EC21, expect a few percent more than in the tables where the UART is not the limit. The
conclusions stay the same. The EG915N was not measured again.

What limits it:

- EG915N over PPP: the modem. The UART never waits for the firmware: 90% of the time it
  sends, and 10% the modem holds it with CTS. At 921600 baud the split is the same.
- EC21 over PPP: the UART, which is in use 99% of the time.
- EC21 over PPP with TLS: the CPU, which is busy about 90% of the time. At 180 to 190
  kB/s it can encrypt no more.
- With little data in flight, the round trip of about 90 ms.
- The MQTT client in the EG915N takes one message per round trip, whatever is in flight.
  The one in the EC21 takes more.
- A message above about 1 KB costs the MQTT client in the EC21 a second round trip, so 1.5 KB
  is slower than 1 KB.

What fails:

- 4 KB messages through the MQTT client in the EC21: 8 of 9 runs failed. This is no fault of
  the modem, the maximum is 1500 bytes. The modem drops a part of the message and then waits
  for the rest. 2 KB messages arrived, but do not rely on that.
- A transparent connection of the EC21 can lose data, with RTS/CTS on: 2 of 18 runs in the
  full list, and one TLS run before that.
- A transparent connection of the EG915N stood still once: `tcp-mqtt1-4k-w16` stopped after
  5 s and did not recover in 85 s.
- None of the 177 runs over PPP failed.

Not explained: plain connections over the stack in the EG915N are slower than TLS ones.
Small packets could be the reason (`AT+QICFG="transpktsize"`), but that is not tested.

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
- Encrypting a 16 KB TLS record takes about 65 ms at 72 MHz. The UART is fed from an
  interrupt, because it stood still for that time otherwise: 68 kB/s instead of 85.
- After a PPP session, an EC21 refuses each command of its own stack that turns the UART
  into a data stream: `AT+QIOPEN` in transparent mode, `AT+QHTTPURL`. An EG915N refuses
  only the first one. So the runs over the modem's own stack come before PPP.
- The MQTT client in an EG915N starts with MQTT 3.1. The firmware sets 3.1.1.
- An EG915N says `OK` to `AT+IPR=1000000` at once but uses the new rate only 1.6 s later.
- `AT+QSSLOPEN` answers `OK` before there is a connection. Only `CONNECT` is one.
- `flush` on a TCP socket of `embassy-net` waits for the acknowledgement. Per message
  that costs a round trip, so the firmware does not use it.
- `embedded-tls` fills its whole write buffer in one record. With more than 16 KB + 128
  bytes, the server ends the connection.
- PPP is `ppproto` 0.2.1. It can lose the frame after a damaged one. `rx_errors` says
  whether there were any.
