# ADR-0003: Time sync: the device asks, the server echoes

## Status
**Current Status**: Accepted

**Date**: 2026-12-14

## Context
Devices set and calibrate their clock from the server's `time` messages. Until now:

- The server sent `{"time": t}` after every device status, and only then.
- The device could not tell how long the message took. It assumed at most 2 s.
- The server stamped `time` after it had written the status to the database, so a busy
  database delayed the message without the device knowing.

A 2 s bound is too wide for a clock that has to stay within a few hundred ms. With it,
the drift estimate needs about 2.3 days to reach 10 ppm, and an offset estimate is
uncertain by up to 2 s.

## Decision
The device asks for the time and the server echoes the request, as in NTP.

```mermaid
sequenceDiagram
    autonumber
    participant D as Device
    participant B as Broker
    participant L as Server event loop
    participant P as Server incoming task

    D->>B: f/{uid}/status
    B->>L: status
    L->>P: queue (database, device task)
    P-->>B: t/{uid}/time {"time": t} (after the database write)
    B-->>D: time (unrequested)
    Note over D: ignored

    D->>B: f/{uid}/time_req {"origin": t1}
    Note over D: t1 = monotonic us
    B->>L: time_req
    Note over L: t2 = rx, t3 = time
    L-->>B: t/{uid}/time {"time": t3, "request": {"origin": t1, "rx": t2}} (QoS 0)
    B-->>D: time (reply)
    Note over D: t4 = monotonic us<br/>bound = (t4 - t1) - (t3 - t2)
```

### Device
- After every status it publishes `f/{uid}/time_req` with `origin`, its monotonic clock
  in µs. A wall-clock step cannot then corrupt the round trip.
- The latency bound of a reply is `(t4 − t1) − (t3 − t2)`: the round trip minus the time the
  server held the request. The true time at `t4` lies in `[time, time + bound]`, as
  `NetworkTime` already defines it. So the drift estimator needs no change.
- A reply whose `origin` does not match the outstanding request is ignored. This also drops
  stale time messages left from an earlier session.
- An unrequested `time` message is ignored. Nothing bounds how long it took: the server sends
  it after a database write, and the broker may hold one from before a reconnect. If a reply
  is lost, the device skips that sample and syncs again after the next status.

### Server
- The MQTT event loop answers `time_req` itself, before any `TopicCodec`. Every manufacturer
  gets it, and no database work adds to the latency.
- It publishes the reply with `try_publish` at QoS 0. The event loop must not await a publish
  (rumqttc deadlock), and the broker must not queue a time reply for an offline device: a late
  one is worse than none.
- Every other message goes to a separate incoming task, in order. Database writes and a slow
  device task no longer delay the event loop, so they cannot delay time replies either.
- The unrequested `time` after every status stays, for older firmware.

### Compatibility

| Firmware | Server | Result |
|---|---|---|
| new | old | The server drops `time_req` and the device ignores the unrequested message: no time sync. Not supported. |
| new | new | The echoed reply sets the bound. The unrequested message is ignored. |
| old | new | Unchanged. Older firmware ignores the unknown `request` field. |

`TopicFromDevice::TimeRequest` is the last variant: its index is part of the postcard wire
format.

## Consequences
- The bound is the real round trip, typically far below 2 s on a cellular link. The drift
  estimate converges in hours, not days, and the offset is known to about half the round trip.
- Load can only widen the bound, never make it wrong:
  - A request queued before the server stamps `rx` counts as network time.
  - Load on the device (an upload in progress) delays `t4` and widens it too.
- Load mostly delays the request leg, so the middle of `[time, time + bound]` can be late.
  An offset estimator should prefer the sample with the smallest bound.
- One extra message per status in each direction.
- New firmware needs a new server for time sync. Deploy the server first. An old server also
  logs a topic parse error for every `time_req`.
- When the incoming queue (1024 messages) is full, the event loop waits for it as before.
  Time replies then wait as well.
