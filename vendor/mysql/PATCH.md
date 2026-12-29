# mysql 28.0.4 (local patch)

Vendored from crates.io `mysql` 28.0.4 (MIT OR Apache-2.0) with one addition:

- `OptsBuilder::tls_server_name(Option<impl Into<String>>)` lets TLS verify and
  send SNI for a server name other than the TCP host. Kuana uses it so a
  database reached through the local SSH tunnel (`127.0.0.1:<port>`) still has
  `SslMode::Verify` check the database's configured host name.

Only the patch's source files are included; tests/examples were left out.
