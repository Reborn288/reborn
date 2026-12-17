# Local patch

This directory contains `grammers-mtproto` 0.12.0 from the crates.io source cache (upstream revision `e61cf8585e1e9969ab81eda9fb4725a1500e2d86`, repository https://codeberg.org/Lonami/grammers).

The local change raises only the maximum accepted incoming MTProto message body size to accommodate Telegram's 1 MiB `upload.getFile` response. The outgoing request size guard remains unchanged. Upstream package license: MIT OR Apache-2.0; see the upstream source headers and package metadata.
