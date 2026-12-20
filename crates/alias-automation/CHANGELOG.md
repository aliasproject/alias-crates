# Changelog

All notable changes to `alias-automation`. Versions follow semver; each is tagged `alias-automation-v<version>`.

## 0.2.0 (unreleased)

- `settle`: answers once the app has drawn its last change and finished its pending work, or once its `timeout_ms` (default 5000, at most 60000) has passed, with `settled` and `waited_ms`. Agents use it between steps instead of sleeping. Listed in `caps`.
- `Host::settled`, with a default that says the app has always settled, so an app that doesn't implement it is unchanged and `settle` answers at once. `Server::settling` tells the app to call `tick` after each frame while a client waits.

## 0.1.0 (2026-12-20)

- First release: the protocol (version 1), the Linux server behind the `Host` trait, and the test session.
- `ping` names the app and its version, and lists in `caps` what it can be asked.
- The messages as JSON Schemas, in `schema/v1/`.
