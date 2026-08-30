//! Split an `.emlx` file into its RFC5322 message bytes and plist
//! trailer: a decimal byte-count line, exactly that many message bytes
//! (LF line endings), then an ignorable XML plist trailer.
