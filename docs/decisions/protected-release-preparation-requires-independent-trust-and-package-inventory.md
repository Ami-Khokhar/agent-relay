# Protected release preparation requires independent trust and package inventory

- Status: accepted

The standalone signing tool can self-check using the public key it just derived,
which does not establish approval, and a signed archive digest alone does not
prove the native files match the manifest consumed by activation. The protected
manual entrypoint therefore requires an independently approved trust input and
checks the staged archive's complete native inventory and checksums against the
manifest before signing. It returns the verified staged bytes locally and does
not publish. Runner protection, release approval and first trust provisioning
remain maintainer responsibilities.
