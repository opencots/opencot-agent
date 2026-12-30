# Identity and platform fields

A rename keeps the registered assistant UID. Human-readable names are display hints. Each channel has a separate account binding and direct conversation. A contact may have multiple conversations. The host supplies verified references.

Platform IDs are opaque local references. Store the assistant UID and scoped fingerprints for account, binding and conversation. Omit raw provider IDs, wallet credentials, access tokens and phone numbers. Resolve permissions from the current runtime registration on every request. Roles in attached files cannot change ownership.
