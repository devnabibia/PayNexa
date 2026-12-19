package main

import (
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net/http"
	"os"
	"os/signal"
	"strconv"
	"strings"
	"syscall"
	"time"

	_ "github.com/jackc/pgx/v5/stdlib"
)

const (
	maxBodyBytes = 256 << 10
	maxClockSkew = 5 * time.Minute
)

type webhookEvent struct {
	Type string `json:"type"`
}

type receiver struct {
	db     *sql.DB
	secret []byte
	now    func() time.Time
}

func verifySignature(secret []byte, timestampHeader, signatureHeader string, body []byte, now time.Time) error {
	if len(secret) == 0 {
		return errors.New("webhook secret is not configured")
	}
	if timestampHeader == "" || signatureHeader == "" {
		return errors.New("signature headers are missing")
	}
	for _, char := range timestampHeader {
		if char < '0' || char > '9' {
			return errors.New("timestamp header is invalid")
		}
	}

	timestamp, err := strconv.ParseInt(timestampHeader, 10, 64)
	if err != nil {
		return errors.New("timestamp header is invalid")
	}
	sentAt := time.Unix(timestamp, 0)
	age := now.Sub(sentAt)
	if age > maxClockSkew || age < -maxClockSkew {
		return errors.New("webhook timestamp is outside the accepted time window")
	}

	var signatureTimestamp string
	var receivedSignature []byte
	for _, part := range strings.Split(signatureHeader, ",") {
		name, value, ok := strings.Cut(strings.TrimSpace(part), "=")
		if !ok || value == "" {
			return errors.New("signature header is malformed")
		}
		switch name {
		case "t":
			if signatureTimestamp != "" {
				return errors.New("signature timestamp is duplicated")
			}
			signatureTimestamp = value
		case "v1":
			if receivedSignature != nil {
				return errors.New("signature is duplicated")
			}
			decoded, decodeErr := hex.DecodeString(value)
			if decodeErr != nil || len(decoded) != sha256.Size {
				return errors.New("signature value is invalid")
			}
			receivedSignature = decoded
		default:
			return errors.New("signature header contains an unsupported field")
		}
	}
	if signatureTimestamp != timestampHeader || receivedSignature == nil {
		return errors.New("signature timestamp does not match the timestamp header")
	}

	mac := hmac.New(sha256.New, secret)
	_, _ = fmt.Fprintf(mac, "%d.", timestamp)
	_, _ = mac.Write(body)
	if !hmac.Equal(receivedSignature, mac.Sum(nil)) {
		return errors.New("webhook signature is invalid")
	}
	return nil
}

func (h *receiver) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
		return
	}

	deliveryID := strings.TrimSpace(r.Header.Get("PayNexa-Delivery"))
	eventHeader := strings.TrimSpace(r.Header.Get("PayNexa-Event"))
	timestamp := strings.TrimSpace(r.Header.Get("PayNexa-Timestamp"))
	signature := strings.TrimSpace(r.Header.Get("PayNexa-Signature"))
	if deliveryID == "" || len(deliveryID) > 160 || eventHeader == "" || len(eventHeader) > 160 {
		http.Error(w, "required PayNexa headers are missing or invalid", http.StatusBadRequest)
		return
	}

	r.Body = http.MaxBytesReader(w, r.Body, maxBodyBytes)
	body, err := io.ReadAll(r.Body)
	if err != nil {
		var tooLarge *http.MaxBytesError
		if errors.As(err, &tooLarge) {
			http.Error(w, "webhook body is too large", http.StatusRequestEntityTooLarge)
			return
		}
		http.Error(w, "could not read webhook body", http.StatusBadRequest)
		return
	}
	if err := verifySignature(h.secret, timestamp, signature, body, h.now()); err != nil {
		http.Error(w, "webhook authentication failed", http.StatusUnauthorized)
		return
	}

	var event webhookEvent
	if err := json.Unmarshal(body, &event); err != nil || strings.TrimSpace(event.Type) == "" {
		http.Error(w, "webhook body is not a valid PayNexa event", http.StatusBadRequest)
		return
	}
	if event.Type != eventHeader {
		http.Error(w, "event header does not match the signed body", http.StatusBadRequest)
		return
	}

	ctx, cancel := context.WithTimeout(r.Context(), 5*time.Second)
	defer cancel()
	tx, err := h.db.BeginTx(ctx, nil)
	if err != nil {
		http.Error(w, "receiver storage is temporarily unavailable", http.StatusServiceUnavailable)
		return
	}
	defer func() { _ = tx.Rollback() }()

	result, err := tx.ExecContext(ctx,
		`insert into paynexa_received_webhooks (delivery_id, event_type, payload)
		 values ($1, $2, $3::jsonb)
		 on conflict (delivery_id) do nothing`,
		deliveryID, event.Type, string(body),
	)
	if err != nil {
		http.Error(w, "could not persist webhook event", http.StatusServiceUnavailable)
		return
	}
	inserted, err := result.RowsAffected()
	if err != nil {
		http.Error(w, "could not confirm webhook persistence", http.StatusServiceUnavailable)
		return
	}
	if inserted == 0 {
		writeJSON(w, http.StatusOK, map[string]string{"status": "duplicate"})
		return
	}
	if err := tx.Commit(); err != nil {
		http.Error(w, "could not commit webhook event", http.StatusServiceUnavailable)
		return
	}
	writeJSON(w, http.StatusAccepted, map[string]string{"status": "accepted"})
}

func writeJSON(w http.ResponseWriter, status int, value any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(value)
}

func main() {
	databaseURL := strings.TrimSpace(os.Getenv("DATABASE_URL"))
	secret := strings.TrimSpace(os.Getenv("PAYNEXA_WEBHOOK_SECRET"))
	if databaseURL == "" || secret == "" {
		log.Fatal("DATABASE_URL and PAYNEXA_WEBHOOK_SECRET must be configured")
	}

	db, err := sql.Open("pgx", databaseURL)
	if err != nil {
		log.Fatalf("open receiver database: %v", err)
	}
	defer db.Close()

	pingCtx, pingCancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer pingCancel()
	if err := db.PingContext(pingCtx); err != nil {
		log.Fatalf("connect to receiver database: %v", err)
	}

	handler := &receiver{db: db, secret: []byte(secret), now: time.Now}
	mux := http.NewServeMux()
	mux.Handle("/webhooks/paynexa", handler)
	mux.HandleFunc("/health", func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodGet {
			http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
			return
		}
		writeJSON(w, http.StatusOK, map[string]string{"status": "ok"})
	})

	port := strings.TrimSpace(os.Getenv("PORT"))
	if port == "" {
		port = "8081"
	}
	server := &http.Server{
		Addr:              ":" + port,
		Handler:           mux,
		ReadHeaderTimeout: 5 * time.Second,
		ReadTimeout:       10 * time.Second,
		WriteTimeout:      10 * time.Second,
		IdleTimeout:       60 * time.Second,
	}

	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	go func() {
		<-ctx.Done()
		shutdownCtx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		_ = server.Shutdown(shutdownCtx)
	}()

	log.Printf("PayNexa example webhook receiver listening on %s", server.Addr)
	if err := server.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
		log.Fatalf("webhook receiver stopped: %v", err)
	}
}
