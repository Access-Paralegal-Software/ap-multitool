/* Checkout constants for the v1.0.1 price list.
   Seat is 199 USD per seat per year. Firm Pack is 1199 USD.
   Seat and Firm Pack use live Stripe Payment Links.
   Do not store a test checkout URL in this file.
   Author: Alan Woodyard.
*/
(function () {
  var ALLOWED_HOSTS = {
    "buy.stripe.com": true,
    "checkout.stripe.com": true,
    "buy.polar.sh": true,
    "checkout.polar.sh": true,
    "polar.sh": true
  };

  var checkout = {
    author: "Alan Woodyard",
    seat: {
      amountUsd: 199,
      period: "year",
      url: "https://buy.stripe.com/8x2eVfehu4Ql0Mn6PpejK00"
    },
    firmPack: {
      amountUsd: 1199,
      url: "https://buy.stripe.com/dRm6oJa1e3Mh52DddNejK01"
    }
  };

  function confirmedUrl(value) {
    if (typeof value !== "string" || value.indexOf("https://") !== 0) {
      return "";
    }
    var host = "";
    try {
      host = new URL(value).hostname.toLowerCase();
    } catch (err) {
      return "";
    }
    if (!ALLOWED_HOSTS[host]) {
      return "";
    }
    return value;
  }

  function wire(id, url, readyLabel, waitingLabel) {
    var node = document.getElementById(id);
    if (!node) {
      return;
    }
    var live = confirmedUrl(url);
    if (!live) {
      node.removeAttribute("href");
      node.setAttribute("aria-disabled", "true");
      node.textContent = waitingLabel;
      return;
    }
    node.setAttribute("href", live);
    node.removeAttribute("aria-disabled");
    node.textContent = readyLabel;
  }

  function apply() {
    wire(
      "btn-seat-purchase",
      checkout.seat.url,
      "Buy the seat license",
      "Seat checkout is not published"
    );
    wire(
      "btn-firm-pack",
      checkout.firmPack.url,
      "Buy the Firm Pack",
      "Firm Pack checkout is not published"
    );
  }

  window.AP_CHECKOUT = checkout;
  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", apply);
  } else {
    apply();
  }
})();
