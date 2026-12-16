//! What shared contacts, payments and gift badges say in the timeline, in
//! Signal Desktop's words (`EmbeddedContact`, `ContactDetail`, `Message`'s
//! `renderPayment` and `renderGiftBadge`, `OutgoingGiftBadgeModal`), for
//! the app and the terminal app alike.

use signal_store::{AddressKind, ContactMethod, ContactMethodKind, PaymentEvent, PostalAddress, SharedContact};

/// A shared contact's title: their name, else their organization.
pub fn contact_title(contact: &SharedContact) -> String {
    contact.display_name().or_else(|| contact.organization.clone()).unwrap_or_else(|| "Unknown contact".into())
}

/// Desktop's `getLabelForPhone` / `getLabelForEmail`: `custom` names a
/// custom kind without a label of its own.
pub fn method_label(method: &ContactMethod, custom: &'static str) -> String {
    match method.kind {
        ContactMethodKind::Home => "Home".into(),
        ContactMethodKind::Mobile => "Mobile".into(),
        ContactMethodKind::Work => "Work".into(),
        ContactMethodKind::Custom => method.label.clone().unwrap_or_else(|| custom.into()),
    }
}

/// A phone number's label.
pub fn phone_label(method: &ContactMethod) -> String {
    method_label(method, "Phone")
}

/// An email address's label.
pub fn email_label(method: &ContactMethod) -> String {
    method_label(method, "Email")
}

/// Desktop's `getLabelForAddress`.
pub fn address_label(address: &PostalAddress) -> String {
    match address.kind {
        AddressKind::Home => "Home".into(),
        AddressKind::Work => "Work".into(),
        AddressKind::Custom => address.label.clone().unwrap_or_else(|| "Address".into()),
    }
}

/// An address's lines, as Desktop's `ContactDetail` writes them.
pub fn address_lines(address: &PostalAddress) -> Vec<String> {
    let mut lines = Vec::new();
    lines.extend(address.street.clone());
    lines.extend(address.pobox.as_ref().map(|p| format!("PO Box {p}")));
    lines.extend(address.neighborhood.clone());
    let place: Vec<&str> = [&address.city, &address.region, &address.postcode].into_iter().flatten().map(String::as_str).collect();
    if !place.is_empty() {
        lines.push(place.join(" "));
    }
    lines.extend(address.country.clone());
    lines
}

/// Under a payment notification: its status is on the phone.
pub const PAYMENT_STATUS: &str = "Check your primary device for this payment’s status";

/// A payment notification's note.
pub fn payment_note(event: &PaymentEvent) -> Option<&str> {
    match event {
        PaymentEvent::Notification { note } => note.as_deref().filter(|n| !n.is_empty()),
        _ => None,
    }
}

/// What an unopened gift badge says (`outgoing`: ours), and what clicking
/// it says.
pub fn gift_unopened(outgoing: bool) -> (&'static str, &'static str) {
    if outgoing {
        ("Tap this message on mobile to view your donation", "Check your phone to view your donation")
    } else {
        ("View this message on mobile to open it", "Check your phone to open this donation")
    }
}

/// An opened gift badge's title.
pub const GIFT_TITLE: &str = "Donation";

/// The button under an opened gift badge: theirs is redeemed, ours opens
/// [`outgoing_gift`].
pub fn gift_button(outgoing: bool) -> &'static str {
    if outgoing { "View" } else { "✓ Redeemed" }
}

/// Desktop's `OutgoingGiftBadgeModal`: its title and text.
pub const OUTGOING_GIFT_TITLE: &str = "Thanks for your support!";

pub fn outgoing_gift(recipient: &str) -> String {
    format!(
        "You've made a donation to Signal on behalf of {recipient}. They'll be given the option to show their support on their profile."
    )
}

/// Desktop's remaining time on a gift badge: days, hours or minutes left,
/// or "Expired".
pub fn gift_remaining(expiration: i64, now: i64) -> String {
    const MINUTE: i64 = 60_000;
    let duration = expiration - now;
    let (days, hours, minutes) = (duration.div_euclid(24 * 60 * MINUTE), duration.div_euclid(60 * MINUTE), duration.div_euclid(MINUTE));
    let plural = |n: i64, one: &str, other: &str| format!("{n} {} remaining", if n == 1 { one } else { other });
    if days > 1 {
        plural(days, "day", "days")
    } else if hours > 1 {
        plural(hours, "hour", "hours")
    } else if minutes > 0 {
        plural(minutes, "minute", "minutes")
    } else {
        "Expired".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remaining_time_reads_as_desktops() {
        let day = 24 * 60 * 60_000;
        assert_eq!(gift_remaining(3 * day + 5, 0), "3 days remaining");
        assert_eq!(gift_remaining(day + 60_000, 0), "24 hours remaining");
        assert_eq!(gift_remaining(90 * 60_000, 0), "90 minutes remaining");
        assert_eq!(gift_remaining(60_000, 0), "1 minute remaining");
        assert_eq!(gift_remaining(-5, 0), "Expired");
    }

    #[test]
    fn addresses_read_as_desktop_writes_them() {
        let address = PostalAddress {
            street: Some("1 Main St".into()),
            pobox: Some("12".into()),
            city: Some("Springfield".into()),
            postcode: Some("00001".into()),
            country: Some("Nowhere".into()),
            ..Default::default()
        };
        assert_eq!(address_lines(&address), ["1 Main St", "PO Box 12", "Springfield 00001", "Nowhere"]);
        assert_eq!(address_label(&address), "Home");
    }

    #[test]
    fn contacts_are_titled_by_name_then_organization() {
        let mut contact = SharedContact { organization: Some("Acme".into()), ..Default::default() };
        assert_eq!(contact_title(&contact), "Acme");
        contact.given_name = "Ada".into();
        assert_eq!(contact_title(&contact), "Ada");
        assert_eq!(contact_title(&SharedContact::default()), "Unknown contact");
        let custom = ContactMethod { value: "x".into(), kind: ContactMethodKind::Custom, label: None };
        assert_eq!((phone_label(&custom), email_label(&custom)), ("Phone".into(), "Email".into()));
    }
}
