//! Parsing of `netsh interface show interface`, kept apart from `win.rs` so it is
//! tested on every platform.

/// Names of the interfaces in `netsh interface show interface` output whose type is not
/// loopback. Columns are separated by runs of spaces and the last one (the name) may
/// itself contain spaces:
///
/// ```text
/// Admin State    State          Type             Interface Name
/// -------------------------------------------------------------
/// Enabled        Connected      Dedicated        Ethernet 2
/// ```
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn parse_interface_names(output: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in output.lines().skip(3) {
        let mut rest = line.trim();
        let mut columns = [""; 3];
        for column in columns.iter_mut() {
            match rest.split_once(char::is_whitespace) {
                Some((head, tail)) => {
                    *column = head;
                    rest = tail.trim_start();
                }
                None => {
                    rest = "";
                    break;
                }
            }
        }
        let [_admin_state, _state, iface_type] = columns;
        if rest.is_empty() || iface_type.eq_ignore_ascii_case("loopback") {
            continue;
        }
        names.push(rest.to_string());
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUTPUT: &str = "\r
Admin State    State          Type             Interface Name\r
-------------------------------------------------------------------------\r
Enabled        Connected      Dedicated        Ethernet\r
Enabled        Disconnected   Dedicated        Ethernet 2\r
Enabled        Connected      Loopback         Loopback Pseudo-Interface 1\r
";

    #[test]
    fn should_list_non_loopback_interfaces_including_names_with_spaces() {
        assert_eq!(
            parse_interface_names(OUTPUT),
            vec!["Ethernet", "Ethernet 2"]
        );
    }

    #[test]
    fn should_ignore_blank_and_short_lines() {
        let text = "\nhdr\n----\n\nEnabled Connected\n";
        assert!(parse_interface_names(text).is_empty());
    }
}
