package paynexa

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strings"
	"time"
)

const maxResponseBytes = 2 << 20

// Client is a dependency-free client for the PayNexa HTTP API.
type Client struct {
	baseURL    string
	apiKey     string
	httpClient *http.Client
}

// NewClient creates a client with a 30-second HTTP timeout.
func NewClient(baseURL, apiKey string) (*Client, error) {
	return NewClientWithHTTPClient(baseURL, apiKey, &http.Client{Timeout: 30 * time.Second})
}

// NewClientWithHTTPClient creates a client using the supplied HTTP client.
// The supplied client should have a finite timeout.
func NewClientWithHTTPClient(baseURL, apiKey string, httpClient *http.Client) (*Client, error) {
	parsed, err := url.Parse(strings.TrimSpace(baseURL))
	if err != nil || parsed.Host == "" || (parsed.Scheme != "http" && parsed.Scheme != "https") {
		return nil, errors.New("PayNexa base URL must be an absolute HTTP or HTTPS URL")
	}
	if parsed.User != nil || parsed.RawQuery != "" || parsed.Fragment != "" {
		return nil, errors.New("PayNexa base URL must not contain credentials, a query, or a fragment")
	}
	key := strings.TrimSpace(apiKey)
	if key == "" || key != apiKey || strings.ContainsAny(key, "\r\n\t ") {
		return nil, errors.New("PayNexa API key is required and must not contain whitespace")
	}
	if httpClient == nil {
		return nil, errors.New("HTTP client is required")
	}
	return &Client{
		baseURL:    strings.TrimRight(parsed.String(), "/"),
		apiKey:     key,
		httpClient: httpClient,
	}, nil
}

// APIError represents a non-2xx response from PayNexa.
type APIError struct {
	StatusCode int
	Body       string
}

func (e *APIError) Error() string {
	if e.Body == "" {
		return fmt.Sprintf("PayNexa API returned HTTP %d", e.StatusCode)
	}
	return fmt.Sprintf("PayNexa API returned HTTP %d: %s", e.StatusCode, e.Body)
}

// Attempt is one provider attempt made for a payment.
type Attempt struct {
	Provider string \`json:"provider"\`
	OK       bool   \`json:"ok"\`
	Message  string \`json:"message"\`
}

// Payment is the normalized payment response returned by PayNexa.
type Payment struct {
	ID             string    \`json:"id"\`
	Amount         int64     \`json:"amount"\`
	Currency       string    \`json:"currency"\`
	Reference      string    \`json:"reference"\`
	Provider       string    \`json:"provider"\`
	Status         string    \`json:"status"\`
	Attempts       []Attempt \`json:"attempts"\`
	Reconciliation string    \`json:"reconciliation"\`
	Invoice        *string   \`json:"invoice"\`
	CreatedAt      uint64    \`json:"created_at"\`
}

// PaymentRouting controls provider preference and failover.
type PaymentRouting struct {
	Prefer   []string \`json:"prefer,omitempty"\`
	Failover *bool    \`json:"failover,omitempty"\`
}

// CreatePaymentRequest contains the fields accepted by POST /v1/payments.
type CreatePaymentRequest struct {
	Amount    int64          \`json:"amount"\`
	Currency  string         \`json:"currency,omitempty"\`
	Reference string         \`json:"reference,omitempty"\`
	Phone     string         \`json:"phone,omitempty"\`
	Routing   PaymentRouting \`json:"routing,omitempty"\`
}

// Invoice is the normalized invoice response returned by PayNexa.
type Invoice struct {
	ID        string \`json:"id"\`
	Reference string \`json:"reference"\`
	Customer  string \`json:"customer"\`
	Amount    int64  \`json:"amount"\`
	Paid      int64  \`json:"paid"\`
	Status    string \`json:"status"\`
}

// CreateInvoiceRequest contains the fields accepted by POST /v1/invoices.
type CreateInvoiceRequest struct {
	Reference string \`json:"reference"\`
	Customer  string \`json:"customer,omitempty"\`
	Amount    int64  \`json:"amount"\`
}

func (c *Client) do(ctx context.Context, method, path string, input, output any, headers map[string]string) error {
	var body io.Reader
	if input != nil {
		encoded, err := json.Marshal(input)
		if err != nil {
			return fmt.Errorf("encode PayNexa request: %w", err)
		}
		body = bytes.NewReader(encoded)
	}
	req, err := http.NewRequestWithContext(ctx, method, c.baseURL+path, body)
	if err != nil {
		return fmt.Errorf("create PayNexa request: %w", err)
	}
	req.Header.Set("Authorization", "Bearer "+c.apiKey)
	req.Header.Set("Accept", "application/json")
	if input != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	for name, value := range headers {
		req.Header.Set(name, value)
	}

	resp, err := c.httpClient.Do(req)
	if err != nil {
		return fmt.Errorf("send PayNexa request: %w", err)
	}
	defer resp.Body.Close()

	data, err := io.ReadAll(io.LimitReader(resp.Body, maxResponseBytes+1))
	if err != nil {
		return fmt.Errorf("read PayNexa response: %w", err)
	}
	if len(data) > maxResponseBytes {
		return fmt.Errorf("PayNexa response exceeded %d bytes", maxResponseBytes)
	}
	if resp.StatusCode < http.StatusOK || resp.StatusCode >= http.StatusMultipleChoices {
		return &APIError{StatusCode: resp.StatusCode, Body: strings.TrimSpace(string(data))}
	}
	if output == nil || len(bytes.TrimSpace(data)) == 0 {
		return nil
	}
	if err := json.Unmarshal(data, output); err != nil {
		return fmt.Errorf("decode PayNexa response: %w", err)
	}
	return nil
}

// CreateInvoice creates an invoice for the authenticated organisation.
func (c *Client) CreateInvoice(ctx context.Context, input CreateInvoiceRequest) (*Invoice, error) {
	var result Invoice
	if err := c.do(ctx, http.MethodPost, "/v1/invoices", input, &result, nil); err != nil {
		return nil, err
	}
	return &result, nil
}

// ListInvoices lists invoices for the authenticated organisation.
func (c *Client) ListInvoices(ctx context.Context) ([]Invoice, error) {
	var result []Invoice
	if err := c.do(ctx, http.MethodGet, "/v1/invoices", nil, &result, nil); err != nil {
		return nil, err
	}
	return result, nil
}

// CreatePayment creates a payment and sends its idempotency key as a header.
// Reuse the same key when retrying the same logical payment operation.
func (c *Client) CreatePayment(ctx context.Context, input CreatePaymentRequest, idempotencyKey string) (*Payment, error) {
	if err := validateIdempotencyKey(idempotencyKey); err != nil {
		return nil, err
	}
	var result Payment
	if err := c.do(ctx, http.MethodPost, "/v1/payments", input, &result, map[string]string{
		"Idempotency-Key": idempotencyKey,
	}); err != nil {
		return nil, err
	}
	return &result, nil
}

// GetPayment returns one payment by its PayNexa payment ID.
func (c *Client) GetPayment(ctx context.Context, paymentID string) (*Payment, error) {
	if strings.TrimSpace(paymentID) == "" || strings.ContainsAny(paymentID, "\r\n") {
		return nil, errors.New("payment ID is required")
	}
	var result Payment
	if err := c.do(ctx, http.MethodGet, "/v1/payments/"+url.PathEscape(paymentID), nil, &result, nil); err != nil {
		return nil, err
	}
	return &result, nil
}

// ListPayments lists payments for the authenticated organisation.
func (c *Client) ListPayments(ctx context.Context) ([]Payment, error) {
	var result []Payment
	if err := c.do(ctx, http.MethodGet, "/v1/payments", nil, &result, nil); err != nil {
		return nil, err
	}
	return result, nil
}

func validateIdempotencyKey(key string) error {
	if len(key) == 0 || len(key) > 128 {
		return errors.New("idempotency key must contain 1-128 printable ASCII characters")
	}
	for _, char := range []byte(key) {
		if char < 33 || char > 126 {
			return errors.New("idempotency key must contain 1-128 printable ASCII characters without whitespace")
		}
	}
	return nil
}
