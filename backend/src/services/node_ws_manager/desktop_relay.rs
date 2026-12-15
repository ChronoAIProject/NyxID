use super::NodeWsManager;
use crate::services::machine_desktop_relay::desktop_packet_id;

impl NodeWsManager {
    pub(crate) fn deliver_desktop_packet(&self, node: &str, fence: &str, data: &[u8]) -> bool {
        if let Some(id) = desktop_packet_id(data) {
            if let Ok(conn) = self.connection_for(node, Some(fence)) {
                conn.desktop_streams.publish(id, data);
            }
            return true;
        }
        false
    }

    #[cfg(test)]
    pub(crate) fn deliver_desktop_frame(
        &self,
        node: &str,
        frame: &nyxid_machine::binary::Frame<'_>,
        data: &[u8],
    ) {
        if let Some(conn) = self.connections.get(node) {
            conn.desktop_streams.publish(frame.id, data);
        }
    }
}
