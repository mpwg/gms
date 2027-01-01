<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Setup and sign-in observations

These are black-box results from the [Jellyfin 12.4.0 reference](README.md)
and local GMS 0.1.0 tests on PostgreSQL 19.0. Use only disposable accounts.
JSON responses used `application/json; charset=utf-8`. Denials of protected
requests had empty bodies. The sign-in errors below used `text/plain`.
The comparison ignores host-specific names and addresses, generated IDs,
timestamps and request identifiers. IDs must still agree within each run.

## Setup

Start with an empty configuration. Read both user paths before the
first submission. Send the initial configuration, a nonempty local
username and password, the remote access setting and the completion
request in that order. Repeat the calls after completion as the initial
administrator, an ordinary account and an anonymous caller.

| Method and path | Initial call | Administrator after completion | Ordinary account | Anonymous after completion |
| --- | --- | --- | --- | --- |
| GET /Startup/Configuration | 200 | 200 | 403 | 401 |
| POST /Startup/Configuration | 204 | 204 | 403 | 401 |
| GET /Startup/FirstUser | 200 | 200 | 403 | 401 |
| GET /Startup/User | 200 | 200 | 403 | 401 |
| POST /Startup/User | 204 | 403 | 403 | 401 |
| POST /Startup/RemoteAccess | 204 | 204 | 403 | 401 |
| POST /Startup/Complete | 204 | 204 | 403 | 401 |

Both servers returned the four setup fields and the name alone for the
first user. A read after a configuration change reflected the new values.
A numeric server name of 7 came back as the string `"7"`, with the omitted
language fields empty. A null configuration or remote access object
returned 400 with a required-body error and the missing argument name.
An empty remote access object returned 204. An empty first-user object
before setup returned 400 with a password error. After setup the same
request returned 403 for the administrator and left the name unchanged.
The GETs have no body or path parameters. Completion takes no input body.

There are setup differences. The reference suggested the container user
before setup, while GMS left the name blank. On a second empty reference,
submitting the first user before reading the initial user returned 404.
GMS supports the direct POST. GMS protects setup settings as soon as the
first account exists. It allows one anonymous completion after that claim.
GMS does not permit replacing the owner through the wizard.

## Sessions

| Request | Observed outcome and subsequent check |
| --- | --- |
| GET /System/Info/Public | Anonymous 200 before and after setup. The completion flag changed and the server ID survived a restart. No required parameters. |
| POST /Users/AuthenticateByName | Valid client and password returned 200 with a user, server ID, device session and token. Missing client metadata or an empty credential object returned 400. An incorrect password returned 401. A correct password after administrative disablement returned 403. No rejected sign-in created a usable session. |
| GET /Users/Me | 200 returned the signed-in account and its policy. The missing, replaced, logged-out or disabled session returned 401. No request body or required path parameters. |
| POST /Sessions/Logout | A valid session returned 204. A second logout, a subsequent profile request and an anonymous logout returned 401. No request body or required path parameters. |
| DELETE /Devices | On a disposable device, the current user profile returned 200 before administrator removal. Removal by device ID returned 204. Profile and logout then returned 401 with empty bodies. A separate device still returned 200 for its own profile. |

The GMS [API tests](../../apps/gms-server/tests/api.rs) compare selected
fields, error responses and the setup role matrix. The [process tests](../../apps/gms-server/tests/identity.rs)
use independent TCP connections and restart the server with the same
database. The [upgrade tests](../../crates/gms-store/tests/setup_owner.rs)
preserve the server and account IDs with zero, one or several administrators.
The [policy tests](../../apps/gms-server/tests/policy.rs) exercise changes
to roles and grants, rejected self-promotion and disabled sessions.

The product and authentication provider names identify GMS. The local
address is advertised for a concrete listen address only. Profile
preferences are defaults. Full policy fields and device capabilities
remain incomplete. Expiry and explicit administrator revocation have
[local tests](../../crates/gms-store/tests/sessions.rs). The GMS store revokes
sessions directly. The HTTP device management routes are tracked in
[#91](https://github.com/mpwg/gms/issues/91). Natural expiry
on the upstream server has not been observed. This record does not count
as an automated replay of every response field.

## User creation

On the disposable Jellyfin 12.4.0 instance, an administrator sent
`POST /Users/New` with a name alone. It returned 200 with an ordinary
user ID, server ID, configuration and policy, without activity times.
Repeating that name returned 400 as plain text. A missing name returned
400 with JSON validation details. A regular user received an empty 403
and anonymous access returned an empty 401.

The [GMS tests](../../apps/gms-server/tests/new_user.rs) check these
outcomes. New GMS users start with no library grants. For an omitted
password, GMS reports no credential and requires activation. The
reference returned true for `EnableAllFolders`, `HasPassword` and
`HasConfiguredPassword` in the same response. The
[one-time link and QR flow](../../docs/development.md#account-activation)
is specific to GMS.
