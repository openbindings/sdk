# Test certificates

Every key and certificate here is public and protects nothing. `server-key.pem` and
`client-key.pem` belong to certificates for `localhost`, 127.0.0.1 and `client.example`,
signed by an authority that only these tests trust. The authorities' own keys were not
kept. `make.sh` makes all of them again.

They are files, and not made by each test run, because the tests would then need OpenSSL on
every system, or one more crate only to write certificates.
