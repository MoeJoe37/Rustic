//! Form autofill for addresses and payment cards (`features.autofill`).
//!
//! Follows HTML §4.10.18.7 `autocomplete` token classification, validates
//! payment card numbers with the Luhn algorithm, never persists CVV/CSC
//! security codes, masks card numbers for UI selection, and refuses to fill
//! payment cards on non-HTTPS origins.

use std::fmt;

/// Maximum stored address profiles per user profile.
pub const MAX_ADDRESS_PROFILES: usize = 128;
/// Maximum stored payment cards per user profile.
pub const MAX_PAYMENT_CARDS: usize = 64;

/// Recognized HTML `autocomplete` field tokens (HTML §4.10.18.7).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AutocompleteToken {
    /// Full name (`name`).
    FullName,
    /// Given / first name (`given-name`).
    GivenName,
    /// Family / last name (`family-name`).
    FamilyName,
    /// Organization (`organization`).
    Organization,
    /// Street address (`street-address` / `address-line1`).
    StreetAddress,
    /// City / locality (`address-level2`).
    City,
    /// State / province / region (`address-level1`).
    Region,
    /// Postal / ZIP code (`postal-code`).
    PostalCode,
    /// Country (`country` / `country-name`).
    Country,
    /// Email (`email`).
    Email,
    /// Telephone (`tel`).
    Tel,
    /// Cardholder name (`cc-name`).
    CcName,
    /// Card number (`cc-number`).
    CcNumber,
    /// Combined expiry MM/YY (`cc-exp`).
    CcExp,
    /// Expiry month (`cc-exp-month`).
    CcExpMonth,
    /// Expiry year (`cc-exp-year`).
    CcExpYear,
}

impl AutocompleteToken {
    /// Parse an HTML `autocomplete` attribute value (taking the final field
    /// token after optional `section-*` / `billing` / `shipping` prefixes).
    pub fn parse(attr: &str) -> Option<Self> {
        let token = attr.split_ascii_whitespace().last()?.to_ascii_lowercase();
        match token.as_str() {
            "name" => Some(Self::FullName),
            "given-name" => Some(Self::GivenName),
            "family-name" => Some(Self::FamilyName),
            "organization" => Some(Self::Organization),
            "street-address" | "address-line1" => Some(Self::StreetAddress),
            "address-level2" => Some(Self::City),
            "address-level1" => Some(Self::Region),
            "postal-code" => Some(Self::PostalCode),
            "country" | "country-name" => Some(Self::Country),
            "email" => Some(Self::Email),
            "tel" => Some(Self::Tel),
            "cc-name" => Some(Self::CcName),
            "cc-number" => Some(Self::CcNumber),
            "cc-exp" => Some(Self::CcExp),
            "cc-exp-month" => Some(Self::CcExpMonth),
            "cc-exp-year" => Some(Self::CcExpYear),
            _ => None,
        }
    }
}

/// A saved postal & contact address profile.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AddressProfile {
    /// Unique profile ID.
    pub id: u64,
    /// Full name.
    pub full_name: String,
    /// Optional organization name.
    pub organization: String,
    /// Street address.
    pub street_address: String,
    /// City / locality.
    pub city: String,
    /// State / province / region.
    pub region: String,
    /// Postal / ZIP code.
    pub postal_code: String,
    /// Country name or ISO code.
    pub country: String,
    /// Email address.
    pub email: String,
    /// Phone number.
    pub phone: String,
}

impl AddressProfile {
    /// Resolve the value for a single address `autocomplete` token.
    pub fn value_for(&self, token: AutocompleteToken) -> Option<String> {
        let v = match token {
            AutocompleteToken::FullName => self.full_name.clone(),
            AutocompleteToken::GivenName => self
                .full_name
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_owned(),
            AutocompleteToken::FamilyName => self
                .full_name
                .split_whitespace()
                .last()
                .unwrap_or("")
                .to_owned(),
            AutocompleteToken::Organization => self.organization.clone(),
            AutocompleteToken::StreetAddress => self.street_address.clone(),
            AutocompleteToken::City => self.city.clone(),
            AutocompleteToken::Region => self.region.clone(),
            AutocompleteToken::PostalCode => self.postal_code.clone(),
            AutocompleteToken::Country => self.country.clone(),
            AutocompleteToken::Email => self.email.clone(),
            AutocompleteToken::Tel => self.phone.clone(),
            _ => return None,
        };
        if v.is_empty() { None } else { Some(v) }
    }
}

/// Payment card network inferred from the IIN/BIN prefix.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CardNetwork {
    /// Visa (starts with 4).
    Visa,
    /// Mastercard (51–55 or 2221–2720).
    Mastercard,
    /// American Express (34 or 37).
    Amex,
    /// Discover (6011 or 65).
    Discover,
    /// Any other valid Luhn card.
    Unknown,
}

/// A saved payment card (CVV/CSC is intentionally never stored).
#[derive(Clone, Eq, PartialEq)]
pub struct PaymentCard {
    /// Unique card ID.
    pub id: u64,
    /// Optional user nickname.
    pub nickname: String,
    /// Name on card.
    pub cardholder_name: String,
    /// Normalized digits-only primary account number.
    pan_digits: String,
    /// Expiration month (`1..=12`).
    pub exp_month: u8,
    /// Expiration year (4-digit, e.g. `2029`).
    pub exp_year: u16,
    /// Detected card network.
    pub network: CardNetwork,
}

impl fmt::Debug for PaymentCard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PaymentCard")
            .field("id", &self.id)
            .field("nickname", &self.nickname)
            .field("masked", &self.masked_number())
            .field("exp", &format!("{:02}/{}", self.exp_month, self.exp_year))
            .finish()
    }
}

impl PaymentCard {
    /// Validate and construct a payment card. Rejects invalid Luhn checksums,
    /// out-of-range lengths (`< 12` or `> 19`), and invalid expiration months.
    pub fn new(
        id: u64,
        nickname: &str,
        cardholder_name: &str,
        raw_number: &str,
        exp_month: u8,
        exp_year: u16,
    ) -> Result<Self, &'static str> {
        let digits: String = raw_number.chars().filter(char::is_ascii_digit).collect();
        if !(12..=19).contains(&digits.len()) || !luhn_valid(&digits) {
            return Err("invalid payment card number");
        }
        if !(1..=12).contains(&exp_month) || !(2000..=2150).contains(&exp_year) {
            return Err("invalid card expiration date");
        }
        let network = detect_network(&digits);
        Ok(Self {
            id,
            nickname: nickname.trim().to_owned(),
            cardholder_name: cardholder_name.trim().to_owned(),
            pan_digits: digits,
            exp_month,
            exp_year,
            network,
        })
    }

    /// Masked display number showing only the last 4 digits (e.g. `•••• 4242`).
    pub fn masked_number(&self) -> String {
        let tail = &self.pan_digits[self.pan_digits.len().saturating_sub(4)..];
        format!("•••• {tail}")
    }

    /// Resolve a field value for a payment card `autocomplete` token.
    pub fn value_for(&self, token: AutocompleteToken) -> Option<String> {
        match token {
            AutocompleteToken::CcName => Some(self.cardholder_name.clone()),
            AutocompleteToken::CcNumber => Some(self.pan_digits.clone()),
            AutocompleteToken::CcExp => {
                Some(format!("{:02}/{:02}", self.exp_month, self.exp_year % 100))
            }
            AutocompleteToken::CcExpMonth => Some(format!("{:02}", self.exp_month)),
            AutocompleteToken::CcExpYear => Some(self.exp_year.to_string()),
            _ => None,
        }
    }
}

/// Check the ISO/IEC 7812 Luhn checksum of an ASCII-digit card number.
pub fn luhn_valid(digits: &str) -> bool {
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let mut sum = 0u32;
    for (idx, b) in digits.bytes().rev().enumerate() {
        let mut d = u32::from(b - b'0');
        if idx % 2 == 1 {
            d *= 2;
            if d > 9 {
                d -= 9;
            }
        }
        sum += d;
    }
    sum % 10 == 0
}

fn detect_network(digits: &str) -> CardNetwork {
    if digits.starts_with('4') {
        return CardNetwork::Visa;
    }
    if digits.starts_with("34") || digits.starts_with("37") {
        return CardNetwork::Amex;
    }
    if digits.starts_with("6011") || digits.starts_with("65") {
        return CardNetwork::Discover;
    }
    if let Some(p2) = digits.get(..2).and_then(|s| s.parse::<u16>().ok()) {
        if (51..=55).contains(&p2) {
            return CardNetwork::Mastercard;
        }
    }
    if let Some(p4) = digits.get(..4).and_then(|s| s.parse::<u16>().ok()) {
        if (2221..=2720).contains(&p4) {
            return CardNetwork::Mastercard;
        }
    }
    CardNetwork::Unknown
}

/// A single form field fill assignment produced for preview/apply.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FillAssignment {
    /// Form field identifier or name.
    pub field_id: String,
    /// Value to write into the field.
    pub value: String,
}

/// Per-profile autofill store for addresses and payment cards.
#[derive(Clone, Debug, Default)]
pub struct AutofillStore {
    next_id: u64,
    addresses: Vec<AddressProfile>,
    cards: Vec<PaymentCard>,
}

impl AutofillStore {
    /// Create an empty autofill store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Stored address profiles.
    pub fn addresses(&self) -> &[AddressProfile] {
        &self.addresses
    }

    /// Stored payment cards.
    pub fn cards(&self) -> &[PaymentCard] {
        &self.cards
    }

    /// Add an address profile, returning its assigned ID.
    pub fn add_address(&mut self, mut profile: AddressProfile) -> Result<u64, &'static str> {
        if self.addresses.len() >= MAX_ADDRESS_PROFILES {
            return Err("address profile limit reached");
        }
        self.next_id = self.next_id.saturating_add(1);
        profile.id = self.next_id;
        let id = profile.id;
        self.addresses.push(profile);
        Ok(id)
    }

    /// Add a validated payment card, returning its assigned ID.
    pub fn add_card(
        &mut self,
        nickname: &str,
        cardholder_name: &str,
        raw_number: &str,
        exp_month: u8,
        exp_year: u16,
    ) -> Result<u64, &'static str> {
        if self.cards.len() >= MAX_PAYMENT_CARDS {
            return Err("payment card limit reached");
        }
        self.next_id = self.next_id.saturating_add(1);
        let id = self.next_id;
        let card = PaymentCard::new(
            id,
            nickname,
            cardholder_name,
            raw_number,
            exp_month,
            exp_year,
        )?;
        self.cards.push(card);
        Ok(id)
    }

    /// Build a fill preview for an address profile against form fields
    /// `(field_id, autocomplete_attr)`.
    pub fn preview_address_fill(
        &self,
        address_id: u64,
        fields: &[(&str, &str)],
    ) -> Option<Vec<FillAssignment>> {
        let profile = self.addresses.iter().find(|a| a.id == address_id)?;
        let mut out = Vec::new();
        for &(field_id, autocomplete) in fields {
            if let Some(tok) = AutocompleteToken::parse(autocomplete) {
                if let Some(val) = profile.value_for(tok) {
                    out.push(FillAssignment {
                        field_id: field_id.to_owned(),
                        value: val,
                    });
                }
            }
        }
        Some(out)
    }

    /// Build a fill preview for a payment card. Strictly refuses non-HTTPS
    /// origins to protect card numbers from plaintext transmission.
    pub fn preview_card_fill(
        &self,
        card_id: u64,
        page_origin: &str,
        fields: &[(&str, &str)],
    ) -> Result<Vec<FillAssignment>, &'static str> {
        if !page_origin
            .trim()
            .to_ascii_lowercase()
            .starts_with("https://")
        {
            return Err("payment card autofill requires an HTTPS origin");
        }
        let card = self
            .cards
            .iter()
            .find(|c| c.id == card_id)
            .ok_or("unknown payment card")?;
        let mut out = Vec::new();
        for &(field_id, autocomplete) in fields {
            if let Some(tok) = AutocompleteToken::parse(autocomplete) {
                if let Some(val) = card.value_for(tok) {
                    out.push(FillAssignment {
                        field_id: field_id.to_owned(),
                        value: val,
                    });
                }
            }
        }
        Ok(out)
    }
}
