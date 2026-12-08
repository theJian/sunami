# Sunami V1 implementation checklist

Source spec: SPEC-v1-implementation-review.md

- [x] T1 Honor the selected permission action
- [ ] T2 Select buffers within the requested context
- [ ] T3 Bind page requests to web contents and origin
- [ ] T4 Release private storage after the last buffer closes
- [ ] T5 Preserve the opener when adopting a popup
- [ ] T6 Own and settle pending page prompts
- [ ] T7 Register downloads once and wire their controls
- [ ] T8 Apply blocker mode per buffer
- [ ] T9 Protect active work from idle suspension
- [ ] T10 Close only the terminal that invokes quit-client
- [ ] T11 Reconnect a dropped SSH tunnel
- [ ] T12 Restore pane layout and focus within context
- [ ] T13 Bound worker retries and support manual recovery
- [ ] T14 Deliver frames independently to every viewer
