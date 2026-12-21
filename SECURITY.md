# Security and privacy

Use a dedicated account and an empty data directory on a trusted machine. Keep directories at `0700` and store files at `0600`. File permissions are not encryption. Treat backups, exported context, query output and diagnostic files as sensitive. Redaction is a safeguard and can miss secrets.

Start with synthetic facts. Review documents, histories, imports and any optional model or network configuration before enabling them. Clients with access to the local service may read or change state. Do not expose the HTTP interface to a network or share a store between untrusted clients. Leave optional integrations disabled unless you control both ends.

For a security issue, use GitHub's **Report a vulnerability** option under Security if available. Otherwise request a private contact channel without disclosing the issue publicly. Include the version, platform and a minimal synthetic reproduction in the private report. Do not attach a real store, private prompts, tokens or raw logs.
