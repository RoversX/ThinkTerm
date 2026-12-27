# Two operating systems at one SSH address

A computer that boots into Windows or Linux can have the same address,
SSH port and account name in both systems. Each SSH service usually has
its own host key. ThinkTerm checks that key before signing in. The system
name that a shell reports after login comes too late to make this decision.

## When the fingerprint changes

A changed key can mean that the connection was intercepted. **Leave the
connection closed until you have verified the entire SHA256 fingerprint**
on the host's own console or with its administrator over a trusted channel.
An SSH service can offer several host keys. Compare the fingerprint with
the public host keys on the running system. If you only changed the
computer you connect *from*, check the destination and any jump host first.

For a host saved in **Remote Hosts**, use **Copy fingerprint** to copy
the complete SHA256 value, even when it wraps. Copying does not trust
the key. The desktop offers these actions.

- **Cancel** leaves the host and its credentials untouched.
- **Save as another system** starts a separate entry. Give it a distinct
  name and enter its own login details. The original host keeps its
  password, sessions and connection settings.
- **Replace fingerprint** is for a verified change to this system, such
  as a reinstall. The password and identity file fields start empty.
  Saving them empty clears the previous selections for this entry.
  Normal SSH defaults and explicit SSH configuration still apply.
- **View matching host** appears if the fingerprint matches a different
  saved system at this address. It opens that record for inspection.
  Check which system is running before connecting.

You can also open a saved host in **Remote Hosts** and use the **SSH host
key** section to enter a fingerprint from a trusted source. Check the
complete value, select **I verified this fingerprint**, then save. Cancel
discards the pending change. Finish or discard any other edits to the
host before starting a review. Saving a fingerprint does not start a
sign-in. A new connection checks the key again.
Disconnect a running or suspended session before reconnecting under a
replacement identity.

## What stays separate

Each additional system gets its own host record, SSH domain and ThinkTerm
Connect domain. Use the entry for the system that is running. Changing
systems never moves a session or its pending input to a different host.
The files panel cannot approve a changed fingerprint. A jump host has its
own identity and must be checked separately.

Ordinary entries continue to use SSH's known hosts. A pinned entry
requires an exact match and never writes to the shared OpenSSH files.
When the server offers several key types, the integrated libssh client
can still use the usual known hosts file to choose which type to ask for.
That preference cannot approve a fingerprint. An explicit known hosts file
or system policy can still reject the key.
ThinkTerm stores the pin sealed with the local credential store. If it
cannot be opened after a restore, verify the fingerprint again in the
editor. A last sign-in fingerprint is only a hint.

An external `ssh` command uses its own settings. The desktop's external
Mosh wrapper cannot enforce a ThinkTerm pin. Use integrated Mosh or SSH
for pinned entries and for addresses shared by multiple saved systems.
A fingerprint warning stops the connection without retrying externally.

## iPhone, iPad and Android

A phone or tablet keeps its own trusted host records. A fingerprint approved
on the desktop does not automatically grant trust on the phone.

When a saved key changes, the app stops before sending login credentials
to that SSH service. Compare the saved and received fingerprints. If the
key matches another saved system, check the suggested record and open it
yourself. If it is new, verify the entire fingerprint and choose **I verified
this fingerprint**. You can also use **Verify a new fingerprint** on a saved
host's details page to enter a verified value before connecting.

- **Save as another system** asks for a distinct name and fresh login
  credentials. The new record starts with automatic connection off.
- **Replace fingerprint** keeps the original host id and asks for fresh
  credentials. Saving ends sessions to this host and sessions that use
  it as a jump host. Reconnect explicitly to use the new identity.
- A jump host's warning names the jump host. Saving another system at
  that address does not redirect the hosts behind it. Edit their jump
  host selection separately if the route should change.

If several accounts share a server, verify a changed key for each account.
A matching key under a different account is a hint. It does not change
the account you selected. A file selected before a fingerprint replacement
must be selected again to upload it to the new system.

Cancelling a review or copying a fingerprint leaves trust unchanged.
An ordinary first connection still asks for approval before signing in.
