# PayNexa Go SDK

A dependency-free Go client for the PayNexa HTTP API.

## Install

```bash
go get github.com/devnabibia/PayNexa/sdk/go
```

## Create an invoice

```go
client, err := paynexa.NewClient("https://your-paynexa-api.example.com", os.Getenv("PAYNEXA_API_KEY"))
if err != nil {
    log.Fatal(err)
}

invoice, err := client.CreateInvoice(ctx, paynexa.CreateInvoiceRequest{
    Reference: "INV-1001",
    Customer:  "Example customer",
    Amount:    125000, // KES minor units
})
if err != nil {
    log.Fatal(err)
}
fmt.Println(invoice.ID, invoice.Status)
```

## Create a payment safely

The SDK requires an idempotency key for every payment request. Reuse the same key when retrying the same logical operation.

```go
payment, err := client.CreatePayment(ctx, paynexa.CreatePaymentRequest{
    Amount:    125000,
    Currency:  "KES",
    Reference: "ORDER-1001",
    Phone:     "254700000000",
    Routing: paynexa.PaymentRouting{
        Prefer: []string{"mpesa", "airtel"},
    },
}, "order-1001-payment")
if err != nil {
    log.Fatal(err)
}
fmt.Println(payment.ID, payment.Status)
```

## Read payment status

```go
payment, err := client.GetPayment(ctx, "pay_123")
if err != nil {
    log.Fatal(err)
}
fmt.Println(payment.Status, payment.Reconciliation)
```

The API key is sent as a bearer token. Keep it in a server-side secret store; do not embed it in browser code or mobile applications. This SDK calls the PayNexa API and does not itself connect to or settle funds with a payment provider. Provider adapters in the current repository are sandbox simulations.
