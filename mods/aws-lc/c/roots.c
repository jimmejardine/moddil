/* The OS's trusted roots, added to a TLS context's store: Windows's "ROOT" certificate store,
 * through CryptoAPI; elsewhere the first bundle file found of those the OSes keep (the one
 * `SSL_CERT_FILE` names first). They are read from the OS once a process and kept, parsed: each
 * context's store takes a reference to each. The certificates go from the OS straight into
 * aws-lc: Moddil code never sees them, only how many were added. */

#include <openssl/bio.h>
#include <openssl/err.h>
#include <openssl/pem.h>
#include <openssl/ssl.h>
#include <openssl/x509.h>

#include "lock.h"

#ifdef _WIN32
#include <wincrypt.h>
#else
#include <stdlib.h>
#endif

/* The roots, once read (`read` says whether they were): kept for as long as the process runs. */
MODDIL_LOCK(lock);
static STACK_OF(X509) *roots = NULL;
static int read = 0;

#ifndef _WIN32
/* Reads every certificate of the PEM bundle at `path` into `into`; whether it held any. */
static int bundle(const char *path, STACK_OF(X509) *into) {
    BIO *in = BIO_new_file(path, "r");
    if (in == NULL) {
        return 0;
    }
    int n = 0;
    X509 *x;
    while ((x = PEM_read_bio_X509(in, NULL, NULL, NULL)) != NULL) {
        if (sk_X509_push(into, x)) {
            n++;
        } else {
            X509_free(x);
        }
    }
    BIO_free(in);
    return n > 0;
}
#endif

/* The OS's roots, read now. */
static STACK_OF(X509) *os_roots(void) {
    STACK_OF(X509) *found = sk_X509_new_null();
    if (found == NULL) {
        return NULL;
    }
#ifdef _WIN32
    HCERTSTORE os = CertOpenSystemStoreW(0, L"ROOT");
    if (os == NULL) {
        return found;
    }
    PCCERT_CONTEXT c = NULL;
    while ((c = CertEnumCertificatesInStore(os, c)) != NULL) {
        const unsigned char *p = c->pbCertEncoded;
        X509 *x = d2i_X509(NULL, &p, (long)c->cbCertEncoded);
        if (x != NULL && !sk_X509_push(found, x)) {
            X509_free(x);
        }
    }
    CertCloseStore(os, 0);
#else
    static const char *const bundles[] = {
        "/etc/ssl/certs/ca-certificates.crt", /* Debian, Ubuntu, Arch, Alpine */
        "/etc/pki/tls/certs/ca-bundle.crt",   /* Fedora, RHEL */
        "/etc/ssl/ca-bundle.pem",             /* openSUSE */
        "/etc/pki/tls/cacert.pem",            /* OpenELEC */
        "/etc/ssl/cert.pem",                  /* macOS, the BSDs, Alpine */
        "/usr/local/etc/ssl/cert.pem",        /* FreeBSD's ports */
    };
    const char *named = getenv("SSL_CERT_FILE");
    int any = named != NULL && named[0] != '\0' && bundle(named, found);
    for (size_t i = 0; !any && i < sizeof(bundles) / sizeof(bundles[0]); i++) {
        any = bundle(bundles[i], found);
    }
#endif
    return found;
}

/* Adds the OS's trusted roots to `ctx`'s store; how many it added, 0 if none were found. */
int moddil_tls_os_roots(SSL_CTX *ctx) {
    moddil_lock(&lock);
    if (!read) {
        roots = os_roots();
        read = 1;
    }
    moddil_unlock(&lock);
    /* Never changed once read, so read here without the lock. */
    X509_STORE *store = SSL_CTX_get_cert_store(ctx);
    int added = 0;
    for (size_t i = 0; roots != NULL && i < sk_X509_num(roots); i++) {
        /* A certificate already there is not an error worth stopping for. */
        if (X509_STORE_add_cert(store, sk_X509_value(roots, i)) == 1) {
            added++;
        }
    }
    ERR_clear_error();
    return added;
}
