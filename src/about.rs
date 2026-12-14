//! Publisher information shown in Help → About.

pub const COMPANY: &str = "Southwest Tech Solutions";
pub const TAGLINE: &str = "On-site and remote IT solutions, serving Southwest Nova Scotia";
pub const LOCATION: &str = "Yarmouth, Nova Scotia, Canada";
pub const PHONE: &str = "(902) 400-3978";
pub const PHONE_URI: &str = "tel:+19024003978";
pub const WEBSITE: &str = "https://swtechsolutions.ca";
pub const WEBSITE_LABEL: &str = "swtechsolutions.ca";
pub const SERVICES: &str = "Business & residential IT support · Networking · Telephone systems (VoIP / PBX) · Websites & hosting";
pub const COPYRIGHT_YEAR: &str = "2026";

pub const LICENSE_NAME: &str = "GNU General Public License v3.0 or later";
pub const LICENSE_URL: &str = "https://www.gnu.org/licenses/gpl-3.0.html";
pub const SOURCE_URL: &str = "https://github.com/swtechsolutions/SWftp";
pub const SOURCE_LABEL: &str = "github.com/swtechsolutions/SWftp";
/// Where users report problems and ask for features.
pub const ISSUES_URL: &str = "https://github.com/swtechsolutions/SWftp/issues";
/// Full texts shown by Help → About (embedded so they're available without the install folder).
pub const LICENSE_TEXT: &str = include_str!("../LICENSE");
pub const THIRD_PARTY_TEXT: &str = include_str!("../THIRD-PARTY-NOTICES.txt");
