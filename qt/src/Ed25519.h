#pragma once

#include <QByteArray>
#include <QCryptographicHash>

// Ed25519 signature verification (RFC 8032), for the release signature the
// in-app updater checks. Verification only: signing happens on the release
// machine (packaging/linux/update-signing.sh, with OpenSSL).
//
// The curve arithmetic is TweetNaCl's (public domain, Bernstein et al.); the
// message is hashed as it streams in, so a large file is never held in memory.
class Ed25519Verifier
{
public:
    static constexpr int PublicKeySize = 32;
    static constexpr int SignatureSize = 64;

    // False when the key or signature is malformed (wrong size, a key that
    // is not a curve point, a non-canonical S); finish() then fails too.
    bool begin(const QByteArray &signature, const QByteArray &publicKey);
    void addData(const char *data, qint64 length);
    void addData(const QByteArray &data) { addData(data.constData(), data.size()); }
    // Whether the signature is valid for everything added since begin()
    bool finish();

    // One-shot form
    static bool verify(const QByteArray &message, const QByteArray &signature, const QByteArray &publicKey);

private:
    QCryptographicHash m_hash{QCryptographicHash::Sha512};
    QByteArray m_signature;
    QByteArray m_publicKey;
    bool m_ok = false;
};
