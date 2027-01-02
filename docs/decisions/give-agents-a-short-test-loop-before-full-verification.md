# Give agents a short test loop before full verification

- Status: accepted
- Number until January 2027: D076

A filename search missed related doorway tests and dotted imports could
resolve an installed package. Keep the existing full verifier and add a
standard-library selector with explicit subsystem groups. Empty and all-skipped
runs fail. Read-only PR checks cover minimum Python, targeted lint and the
relevant native and Rust tests without invoking any model. Runtime dependencies,
public protocols and Gatekeeper's merge policy stay unchanged.
