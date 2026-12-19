package main

import (
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"testing"
	"time"
)

func testSignature(secret string, timestamp int64, body []byte) string {
	mac := hmac.New(sha256.New, []byte(secret))
	_, _ = fmt.Fprintf(mac, "%d.", timestamp)
	_, _ = mac.Write(body)
	return fmt.Sprintf("t=%d,v1=%s", timestamp, hex.EncodeToString(mac.Sum(nil)))
}

func TestVerifySignatureAcceptsValidDelivery(t *testing.T) {
	secret := "whsec_example_test_secret"
	body := []byte(`{"type":"payment.succeeded","data":{"id":"pay_123"}}`)
	now := time.Unix(1_800_000_000, 0)
	timestamp := now.Unix()

	if err := verifySignature([]byte(secret), fmt.Sprint(timestamp), testSignature(secret, timestamp, body), body, now); err != nil {
		t.Fatalf("valid signature rejected: %v", err)
	}
}

func TestVerifySignatureRejectsTampering(t *testing.T) {
	secret := "whsec_example_test_secret"
	body := []byte(`{"type":"payment.succeeded"}`)
	now := time.Unix(1_800_000_000, 0)
	timestamp := now.Unix()
	signature := testSignature(secret, timestamp, body)
	tampered := []byte(`{"type":"payment.failed"}`)

	if err := verifySignature([]byte(secret), fmt.Sprint(timestamp), signature, tampered, now); err == nil {
		t.Fatal("tampered body was accepted")
	}
}

func TestVerifySignatureRejectsStaleTimestamp(t *testing.T) {
	secret := "whsec_example_test_secret"
	body := []byte(`{"type":"payment.succeeded"}`)
	now := time.Unix(1_800_000_000, 0)
	timestamp := now.Add(-maxClockSkew - time.Second).Unix()

	if err := verifySignature([]byte(secret), fmt.Sprint(timestamp), testSignature(secret, timestamp, body), body, now); err == nil {
		t.Fatal("stale timestamp was accepted")
	}
}

func TestVerifySignatureRequiresMatchingTimestampHeaders(t *testing.T) {
	secret := "whsec_example_test_secret"
	body := []byte(`{"type":"payment.succeeded"}`)
	now := time.Unix(1_800_000_000, 0)
	timestamp := now.Unix()

	if err := verifySignature([]byte(secret), fmt.Sprint(timestamp), testSignature(secret, timestamp+1, body), body, now); err == nil {
		t.Fatal("mismatched timestamp headers were accepted")
	}
}
