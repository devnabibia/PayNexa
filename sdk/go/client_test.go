package paynexa

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"testing"
)

func TestNewClientValidatesConfiguration(t *testing.T) {
	t.Parallel()
	if _, err := NewClient("not-a-url", "nc_test_key"); err == nil {
		t.Fatal("expected invalid URL to fail")
	}
	if _, err := NewClient("http://localhost:8080", ""); err == nil {
		t.Fatal("expected empty API key to fail")
	}
	if _, err := NewClient("http://user:pass@localhost:8080", "nc_test_key"); err == nil {
		t.Fatal("expected URL credentials to fail")
	}
}

func TestCreatePaymentSendsAuthAndIdempotencyHeaders(t *testing.T) {
	t.Parallel()
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/v1/payments" {
			t.Fatalf("unexpected request: %s %s", r.Method, r.URL.Path)
		}
		if got := r.Header.Get("Authorization"); got != "Bearer nc_test_example" {
			t.Fatalf("unexpected Authorization header: %q", got)
		}
		if got := r.Header.Get("Idempotency-Key"); got != "order-2026-001" {
			t.Fatalf("unexpected Idempotency-Key: %q", got)
		}
		var input CreatePaymentRequest
		if err := json.NewDecoder(r.Body).Decode(&input); err != nil {
			t.Fatalf("decode request body: %v", err)
		}
		if input.Amount != 25000 || input.Currency != "KES" || input.Reference != "ORDER-001" {
			t.Fatalf("unexpected request body: %#v", input)
		}
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(http.StatusCreated)
		_ = json.NewEncoder(w).Encode(Payment{
			ID: "pay_example", Amount: 25000, Currency: "KES",
			Status: "succeeded", Reconciliation: "pending",
		})
	}))
	defer server.Close()

	client, err := NewClient(server.URL, "nc_test_example")
	if err != nil {
		t.Fatal(err)
	}
	payment, err := client.CreatePayment(context.Background(), CreatePaymentRequest{
		Amount: 25000, Currency: "KES", Reference: "ORDER-001",
	}, "order-2026-001")
	if err != nil {
		t.Fatal(err)
	}
	if payment.ID != "pay_example" || payment.Status != "succeeded" {
		t.Fatalf("unexpected payment response: %#v", payment)
	}
}

func TestCreatePaymentRequiresIdempotencyKey(t *testing.T) {
	t.Parallel()
	client, err := NewClient("http://localhost:8080", "nc_test_key")
	if err != nil {
		t.Fatal(err)
	}
	for _, key := range []string{"", "has whitespace", "line\nbreak"} {
		if _, err := client.CreatePayment(context.Background(), CreatePaymentRequest{Amount: 1}, key); err == nil {
			t.Fatalf("expected key %q to be rejected", key)
		}
	}
}

func TestAPIErrorPreservesStatusAndBody(t *testing.T) {
	t.Parallel()
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		http.Error(w, "invoice reference already exists", http.StatusConflict)
	}))
	defer server.Close()

	client, err := NewClient(server.URL, "nc_test_example")
	if err != nil {
		t.Fatal(err)
	}
	_, err = client.CreateInvoice(context.Background(), CreateInvoiceRequest{
		Reference: "INV-1001", Amount: 1000,
	})
	var apiErr *APIError
	if !errors.As(err, &apiErr) {
		t.Fatalf("expected APIError, got %v", err)
	}
	if apiErr.StatusCode != http.StatusConflict {
		t.Fatalf("unexpected status code: %d", apiErr.StatusCode)
	}
	if apiErr.Body == "" {
		t.Fatal("expected response body to be preserved")
	}
}
