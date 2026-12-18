#!/usr/bin/env python3
"""A fake Meta SIP edge answering calls the deployment PLACES to a WhatsApp user, for deploy/e2e/whatsapp.sh.
Standard library only, plus the repo's own srtp.py, teams_fake.py and whatsapp_fake.py.

whatsapp_fake.py is a WhatsApp user calling in; this is the other direction. It listens as a TLS server where
the deployment's static `whatsapp` gateway group points (SIPHON_PBX_WHATSAPP_PROXY) and behaves the way Meta's
edge does toward a business:

  * the first INVITE of a call is challenged with `407 Proxy Authentication Required` (RFC 3261 section 22.3,
    RFC 2617 digest, MD5, qop=auth); the same INVITE again is accepted only with a digest that verifies for the
    business number's username and password, and refused 403 otherwise;
  * an accepted INVITE is answered 200 with SDES-SRTP (AES_CM_128_HMAC_SHA1_80) and Opus, the payload type it
    was offered, and real SRTP then flows both ways exactly as whatsapp_fake.py carries it;
  * **any re-INVITE or UPDATE is recorded and refused 488**, because Meta fails a call on either.

One JSON object per event is appended to --log (an `invite` for every INVITE with how its digest fared, the
identity it presented, its Request-URI and its offer; `reinvite`; `media` when the call ends), so the script
asserts on what reached Meta and not on what the deployment says it sent.
"""

import argparse
import hashlib
import json
import re
import secrets
import socket
import ssl
import sys
import threading

import teams_fake
import whatsapp_fake

REALM = "wa.meta.vc"


def md5_hex(text):
    return hashlib.md5(text.encode()).hexdigest()


def digest_response(username, realm, password, method, uri, nonce, nonce_count, client_nonce, qop):
    """The `response` value of RFC 2617 section 3.2.2 with MD5: H(H(user:realm:password):nonce:nc:cnonce:qop:
    H(method:uri)), or without a qop (RFC 2069) H(H(user:realm:password):nonce:H(method:uri))."""
    first = md5_hex("%s:%s:%s" % (username, realm, password))
    second = md5_hex("%s:%s" % (method, uri))
    if qop:
        return md5_hex("%s:%s:%s:%s:%s:%s" % (first, nonce, nonce_count, client_nonce, qop, second))
    return md5_hex("%s:%s:%s" % (first, nonce, second))


def parse_authorization(value):
    """The parameters of a `Digest ...` credentials header as a dict with lower-case names; `{}` for anything
    that is not Digest."""
    if not value or not value.lower().startswith("digest "):
        return {}
    parameters = {}
    for name, quoted, bare in re.findall(r'(\w+)\s*=\s*(?:"([^"]*)"|([^,\s]+))', value[7:]):
        parameters[name.lower()] = quoted if quoted or not bare else bare
    return parameters


def verify(value, method, username, password, nonces):
    """`"ok"` when `value` is credentials that verify for this username and password against a nonce this side
    issued, else the reason they do not: `"missing"`, `"wrong username"`, `"unknown nonce"` or
    `"wrong response"`."""
    parameters = parse_authorization(value)
    if not parameters:
        return "missing"
    if parameters.get("username") != username:
        return "wrong username"
    if parameters.get("nonce") not in nonces:
        return "unknown nonce"
    expected = digest_response(username, parameters.get("realm", ""), password, method,
                               parameters.get("uri", ""), parameters["nonce"], parameters.get("nc", ""),
                               parameters.get("cnonce", ""), parameters.get("qop"))
    return "ok" if secrets.compare_digest(expected, parameters.get("response", "")) else "wrong response"


def opus_payload_type(sdp):
    """The payload type an offer gives Opus, or None."""
    for number, name in whatsapp_fake.rtpmaps(sdp).items():
        if name.lower().startswith("opus/"):
            return number
    return None


def answer_sdp(address, port, inline, offer_sdp, tag):
    """The answer to an offer: SDES-SRTP, the offer's Opus payload type, and telephone events if offered."""
    payload_type = opus_payload_type(offer_sdp)
    return "\r\n".join([
        "v=0",
        "o=- %d 1 IN IP4 %s" % (secrets.randbelow(1 << 31), address),
        "s=-",
        "c=IN IP4 %s" % address,
        "t=0 0",
        "m=audio %d RTP/SAVP %d" % (port, payload_type),
        "a=rtpmap:%d opus/48000/2" % payload_type,
        "a=crypto:%s AES_CM_128_HMAC_SHA1_80 inline:%s" % (tag, inline),
        "a=sendrecv",
        "a=ptime:20",
        "",
    ])


def serve(arguments):
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(arguments.cert, arguments.key)
    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    host, port = arguments.listen.rsplit(":", 1)
    listener.bind((host, int(port)))
    listener.listen(16)
    log_lock = threading.Lock()
    nonces = set()
    calls = {}
    calls_lock = threading.Lock()

    def log(entry):
        with log_lock, open(arguments.log, "a") as handle:
            handle.write(json.dumps(entry) + "\n")

    def finish(call_id):
        with calls_lock:
            entry = calls.pop(call_id, None)
        if entry:
            entry[1].join(timeout=arguments.talk + 2)
            log({"event": "media", "call_id": call_id, **entry[0].summary()})

    def handle(raw, peer):
        raw.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        try:
            sock = context.wrap_socket(raw, server_side=True)
        except (ssl.SSLError, OSError) as error:
            log({"event": "handshake_refused", "peer": "%s:%d" % peer, "error": str(error)})
            return
        connection = teams_fake.Connection(sock)
        answered = set()
        try:
            while True:
                message = connection.read()
                line = teams_fake.request_line(message)
                if line is None:
                    continue
                method, uri = line
                call_id = teams_fake.header(message, "Call-ID")
                if method == "INVITE" and call_id in answered:
                    log({"event": "reinvite", "method": method, "call_id": call_id})
                    connection.send(teams_fake.response(message, "488 Not Acceptable Here"))
                elif method == "UPDATE":
                    log({"event": "reinvite", "method": method, "call_id": call_id})
                    connection.send(teams_fake.response(message, "488 Not Acceptable Here"))
                elif method == "INVITE":
                    on_invite(connection, message, uri, call_id, answered)
                elif method == "BYE":
                    connection.send(teams_fake.response(message, "200 OK"))
                    finish(call_id)
                elif method != "ACK":
                    connection.send(teams_fake.response(message, "200 OK"))
        except (ConnectionError, OSError, ssl.SSLError):
            pass
        finally:
            for call_id in answered:
                finish(call_id)

    def on_invite(connection, message, uri, call_id, answered):
        credentials = teams_fake.header(message, "Proxy-Authorization") or teams_fake.header(message, "Authorization")
        verdict = verify(credentials, "INVITE", arguments.username, arguments.password, nonces)
        body = teams_fake.body_of(message)
        log({
            "event": "invite",
            "call_id": call_id,
            "uri": uri,
            "from": teams_fake.header(message, "From"),
            "to": teams_fake.header(message, "To"),
            "p_asserted_identity": teams_fake.header(message, "P-Asserted-Identity"),
            "digest": verdict,
            "digest_username": parse_authorization(credentials).get("username"),
            "offer": teams_fake.media_of(body),
            "offer_rtpmap": whatsapp_fake.rtpmaps(body),
        })
        if verdict == "missing":
            nonce = secrets.token_hex(16)
            nonces.add(nonce)
            connection.send(teams_fake.response(message, "407 Proxy Authentication Required", [
                'Proxy-Authenticate: Digest realm="%s", nonce="%s", algorithm=MD5, qop="auth"' % (REALM, nonce)]))
            return
        if verdict != "ok":
            connection.send(teams_fake.response(message, "403 Forbidden"))
            return
        offer = teams_fake.media_of(body)
        if not offer or offer["transport"] != "RTP/SAVP" or opus_payload_type(body) is None:
            connection.send(teams_fake.response(message, "488 Not Acceptable Here"))
            return
        to = "%s;tag=ms%s" % (teams_fake.header(message, "To"), secrets.token_hex(4))
        contact = "Contact: <sip:%s:%s;transport=tls>" % (arguments.listen.rsplit(":", 1)[0], port)
        media = whatsapp_fake.Media(arguments.media_address)
        answer = answer_sdp(arguments.media_address, media.port, media.inline, body, offer["crypto_tag"] or "1")
        connection.send(teams_fake.response(message, "100 Trying", to=to))
        connection.send(teams_fake.response(message, "200 OK", [contact], body=answer, to=to))
        thread = threading.Thread(target=media.run, args=(offer, arguments.talk), daemon=True)
        thread.start()
        with calls_lock:
            calls[call_id] = (media, thread)
        answered.add(call_id)

    print("LISTENING", flush=True)
    while True:
        raw, peer = listener.accept()
        threading.Thread(target=handle, args=(raw, peer), daemon=True).start()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--listen", required=True, help="host:port to listen on over TLS")
    parser.add_argument("--cert", required=True)
    parser.add_argument("--key", required=True)
    parser.add_argument("--username", required=True, help="the digest username the business number is known by")
    parser.add_argument("--password", required=True, help="the password Meta holds for it")
    parser.add_argument("--log", required=True)
    parser.add_argument("--media-address", default="127.0.0.1")
    parser.add_argument("--talk", type=float, default=8.0, help="seconds of media sent at most per call")
    return serve(parser.parse_args())


if __name__ == "__main__":
    sys.exit(main())
