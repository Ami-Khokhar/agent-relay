# Pressure admission aliases share validation and cause-neutral refusal advice

- Status: accepted
- Number until January 2027: D021

The admission threshold accepts the first nonempty `AGENT_RELAY_ADMIT_BELOW` or
`A2A_RELAY_ADMIT_BELOW`, matching adjacent pressure settings. Startup validates the selected
value and names that variable on error; each pressure snapshot still reads the setting.
A refusal with readings asks the owner to address those readings and retry, since swap and
temperature warnings are not necessarily fixed by freeing memory. A calm host refused by
an `ok` threshold instead names the setting. Verdict thresholds and active-run stops are
unchanged.
