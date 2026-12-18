/* The OS's trusted roots, added to a TLS context's store: Windows's "ROOT" certificate store,
 * through CryptoAPI; elsewhere the first bundle file found of those the OSes keep (the one
 * `SSL_CERT_FILE` names first). The certificates go from the OS straight into aws-lc: Moddil
 * code never sees them, only how many were added. */

#include <openssl/err.h>
#include <openssl/ssl.h>
#include <openssl/x509.h>

#ifdef _WIN32
#include <windows.h>
#include <wincrypt.h>
#else
#include <stdlib.h>
#include <unistd.h>
#endif

/* Adds the OS's trusted roots to `ctx`'s store; how many it added (1 for a bundle file, whose
 * count aws-lc does not give), 0 if none were found. */
int moddil_tls_os_roots(SSL_CTX *ctx) {
    X509_STORE *store = SSL_CTX_get_cert_store(ctx);
    int added = 0;
#ifdef _WIN32
    HCERTSTORE os = CertOpenSystemStoreW(0, L"ROOT");
    if (os == NULL) {
        return 0;
    }
    PCCERT_CONTEXT c = NULL;
    while ((c = CertEnumCertificatesInStore(os, c)) != NULL) {
        const unsigned char *p = c->pbCertEncoded;
        X509 *x = d2i_X509(NULL, &p, (long)c->cbCertEncoded);
        if (x == NULL) {
            continue;
        }
        /* A certificate already there is not an error worth stopping for. */
        if (X509_STORE_add_cert(store, x) == 1) {
            added++;
        }
        X509_free(x);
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
    if (named != NULL && named[0] != '\0' && access(named, R_OK) == 0 &&
        X509_STORE_load_locations(store, named, NULL) == 1) {
        added = 1;
    }
    for (size_t i = 0; added == 0 && i < sizeof(bundles) / sizeof(bundles[0]); i++) {
        if (access(bundles[i], R_OK) == 0 &&
            X509_STORE_load_locations(store, bundles[i], NULL) == 1) {
            added = 1;
        }
    }
#endif
    ERR_clear_error();
    return added;
}
