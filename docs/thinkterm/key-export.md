# Exporting a host's key from the phone

The phone keeps a private key for each host that signs in with one: made
on the phone, imported, or pasted. The host's editor shows only whether one
is kept; the key itself leaves the phone only as a file, exported on
purpose. On the host's page, under Authentication, **Export private key…**
does that.

1. The phone's own check comes first: Face ID or a fingerprint, or the
   passcode, PIN or pattern in their place, whether the app lock is on or
   not. A phone with no screen lock has nothing to check with, and goes
   straight on.
2. A passphrase for the file may be given, typed twice. With one, the file
   is locked as `ssh-keygen` locks a key: OpenSSH's own format, bcrypt with
   16 rounds, AES-256-CTR. OpenSSH 6.5 and later reads it, and asks for the
   passphrase when the key is used. Without one, the file holds the key as
   the phone keeps it, unlocked.
3. The system's save dialog asks where the file goes: Files on an iPhone,
   any place a storage app offers on Android. The file is named for the
   kind of key and the host, `id_ed25519_web` for an Ed25519 key of a host
   called web, and can be renamed there.

A key that already has a passphrase of its own goes out as it is kept,
still locked with that passphrase. So does a security key's file: what
signs stays on the security key, and the file only lets that key sign in
where it is at hand.

The file is written once, where it was asked to go. No other app is handed
the key: there is no share sheet and no clipboard for a private key. On
Android the text is written from memory straight into the file picked.

On a computer, `ssh` uses a key file only when no one else can read it:

```
chmod 600 ~/.ssh/id_ed25519_web
```

The public half is on the same page, with **Copy public key**, for the
host's `~/.ssh/authorized_keys`.
