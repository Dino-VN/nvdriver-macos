use alloc::vec::Vec;
use nv_core::gpu::ga10x_gsp::{self as wire, GSP_PAGE, Queues, function};
use nv_core::gpu::gsp_rpc::{GspAbiVersion, RpcHeader};
use nv_core::gpu::gsp_sequencer::{SequencerHost, execute_rpc_sequencer};
use nv_core::gpu::registers::RegisterIo;
use nv_core_abi::NvStatus;

use crate::fw::{invalid_data, workspace};
use crate::hal_dma::{BootDma, DmaPool, Region};
use crate::hal_time::{Clock, poll};
use crate::tu106::GSP;

// R580 shares producer/consumer indices in sysmem (reference/nvdriver/src/
// nvidia/kernel/ga10x_gsp.rs: libos_init, push and recv).
pub(crate) const QUEUE_BYTES: u64 = 0x4_0000;
pub(crate) const DOORBELL: u32 = GSP + 0xc00;
const ABI: GspAbiVersion = GspAbiVersion::R580;
const FRAME_HEADER: usize = wire::ELEMENT_HEADER_BYTES + wire::RPC_HEADER_BYTES;

pub(crate) struct GspQueue {
    layout: Queues,
    memory: Region,
    scratch: Vec<u8>,
    sequence: u32,
}

impl GspQueue {
    pub fn stage(dma: &mut DmaPool<impl BootDma>, rmargs: Region) -> Result<Self, NvStatus> {
        let layout = Queues::new(QUEUE_BYTES);
        let memory = dma.allocate(layout.total_bytes())?;
        let mut scratch = workspace(wire::MAX_ELEMENT_BYTES)?;
        let headers = &mut scratch[..(layout.cmdq + GSP_PAGE) as usize];
        layout
            .write_headers(headers, memory.address)
            .map_err(invalid_data)?;
        dma.write(memory, 0, headers)?;
        let args = &mut scratch[..GSP_PAGE as usize];
        args.fill(0);
        layout
            .write_rm_args(args, memory.address)
            .map_err(invalid_data)?;
        dma.write(rmargs, 0, args)?;
        Ok(Self {
            layout,
            memory,
            scratch,
            sequence: 0,
        })
    }

    fn index(&self, dma: &DmaPool<impl BootDma>, offset: u64) -> Result<u32, NvStatus> {
        let index = dma.load_word(self.memory, offset)?;
        if index >= self.layout.count {
            return Err(NvStatus::INVALID_DATA);
        }
        Ok(index)
    }

    pub fn push(
        &mut self,
        dma: &DmaPool<impl BootDma>,
        function: u32,
        payload: &[u8],
    ) -> Result<u32, NvStatus> {
        let seq = self.sequence;
        let len = wire::frame_element_abi(&mut self.scratch, function, payload, seq, seq, ABI)
            .map_err(invalid_data)?;
        let q = self.layout;
        let head = self.index(dma, q.cmdq_write_ptr())?;
        let tail = self.index(dma, q.cmdq_read_ptr())?;
        let free = (tail + q.count - head - 1) % q.count;
        let pages = (len as u64).div_ceil(GSP_PAGE) as u32;
        if free < pages {
            return Err(NvStatus::INSUFFICIENT_RESOURCES);
        }
        let first = len.min(((q.count - head) as u64 * GSP_PAGE) as usize);
        dma.write_shared(self.memory, q.cmdq_entry(head), &self.scratch[..first])?;
        if first < len {
            dma.write_shared(self.memory, q.cmdq_entry(0), &self.scratch[first..len])?;
        }
        dma.store_word(self.memory, q.cmdq_write_ptr(), (head + pages) % q.count)?;
        self.sequence = seq.wrapping_add(1);
        Ok(seq)
    }

    pub fn notify(dma: &DmaPool<impl BootDma>, io: &mut impl RegisterIo) -> Result<(), NvStatus> {
        dma.backend().fence();
        io.write32(DOORBELL, 0)
    }

    pub fn send(
        &mut self,
        dma: &DmaPool<impl BootDma>,
        io: &mut impl RegisterIo,
        function: u32,
        payload: &[u8],
    ) -> Result<u32, NvStatus> {
        let seq = self.push(dma, function, payload)?;
        Self::notify(dma, io)?;
        Ok(seq)
    }

    fn receive(&mut self, dma: &DmaPool<impl BootDma>) -> Result<Option<RpcHeader>, NvStatus> {
        let q = self.layout;
        let head = self.index(dma, q.msgq_write_ptr())?;
        let tail = self.index(dma, q.msgq_read_ptr())?;
        let used = (head + q.count - tail) % q.count;
        if used == 0 {
            return Ok(None);
        }
        let mut header = [0; FRAME_HEADER];
        dma.read_shared(self.memory, q.msgq_entry(tail), &mut header)?;
        let reply = RpcHeader::decode(&header[wire::ELEMENT_HEADER_BYTES..])
            .map_err(|_| NvStatus::INVALID_DATA)?;
        let len = reply.length as usize - wire::RPC_HEADER_BYTES;
        let pages = wire::element_pages(&header, ABI).map_err(invalid_data)?;
        if pages == 0
            || pages > used
            || pages as u64 * GSP_PAGE > self.scratch.len() as u64
            || pages as u64 * GSP_PAGE < (FRAME_HEADER + len) as u64
            || len > self.scratch.len() - FRAME_HEADER
        {
            return Err(NvStatus::INVALID_DATA);
        }
        let first = len.min(((q.count - tail) as u64 * GSP_PAGE) as usize - FRAME_HEADER);
        dma.read_shared(
            self.memory,
            q.msgq_entry(tail) + FRAME_HEADER as u64,
            &mut self.scratch[..first],
        )?;
        if first < len {
            dma.read_shared(self.memory, q.msgq_entry(0), &mut self.scratch[first..len])?;
        }
        dma.store_word(self.memory, q.msgq_read_ptr(), (tail + pages) % q.count)?;
        Ok(Some(reply))
    }

    pub fn wait(
        &mut self,
        dma: &DmaPool<impl BootDma>,
        io: &mut (impl Clock + SequencerHost),
        function: u32,
        sequence: Option<u32>,
        timeout_ms: u32,
    ) -> Result<&[u8], NvStatus> {
        let (status, payload) = self.wait_reply(dma, io, function, sequence, timeout_ms)?;
        if status == 0 {
            Ok(payload)
        } else {
            Err(NvStatus(status))
        }
    }

    pub fn wait_reply(
        &mut self,
        dma: &DmaPool<impl BootDma>,
        io: &mut (impl Clock + SequencerHost),
        function: u32,
        sequence: Option<u32>,
        timeout_ms: u32,
    ) -> Result<(u32, &[u8]), NvStatus> {
        let mut result = (0, 0);
        poll(io, timeout_ms, false, |io| {
            // Drain ready events up to one ring per iteration so the deadline
            // is still checked if the firmware keeps producing messages.
            for _ in 0..self.layout.count {
                let Some(reply) = self.receive(dma)? else {
                    break;
                };
                if reply.function == function && sequence.is_none_or(|seq| seq == reply.sequence) {
                    result = (
                        reply.rpc_result,
                        reply.length as usize - wire::RPC_HEADER_BYTES,
                    );
                    return Ok(true);
                }
                self.handle_background(io, reply)?;
            }
            Ok(false)
        })?;
        Ok((result.0, &self.scratch[..result.1]))
    }

    /// The serialized display wait owns the receive queue between RPCs.
    pub fn service_events(
        &mut self,
        dma: &DmaPool<impl BootDma>,
        io: &mut impl SequencerHost,
    ) -> Result<(), NvStatus> {
        for _ in 0..self.layout.count {
            let Some(reply) = self.receive(dma)? else {
                break;
            };
            self.handle_background(io, reply)?;
        }
        Ok(())
    }

    fn handle_background(
        &self,
        io: &mut impl SequencerHost,
        reply: RpcHeader,
    ) -> Result<(), NvStatus> {
        if reply.function == function::EVENT_RUN_CPU_SEQUENCER {
            let len = reply.length as usize - wire::RPC_HEADER_BYTES;
            execute_rpc_sequencer(io, &self.scratch[..len])?;
        } else if matches!(
            reply.function,
            function::GSP_SET_SYSTEM_INFO | function::SET_REGISTRY
        ) && reply.rpc_result != 0
        {
            return Err(reply.status());
        }
        #[cfg(not(test))]
        if reply.function == function::EVENT_OS_ERROR_LOG {
            let len = reply.length as usize - wire::RPC_HEADER_BYTES;
            // ga10x_gsp.rs:event in nvdriver decodes rpc_os_error_log_v17_00.
            if let Some((fields, message)) = self.scratch[..len.min(144)].split_at_checked(16) {
                let dword = |offset| wire::rd32(fields, offset).unwrap_or(0);
                let end = message
                    .iter()
                    .position(|&byte| byte == 0)
                    .unwrap_or(message.len());
                let message = core::str::from_utf8(&message[..end]).unwrap_or("");
                crate::ffi::log(format_args!(
                    "GSP-RM Xid={} runlist={} channel={} {message}",
                    dword(0),
                    dword(8),
                    dword(12),
                ));
            }
        }
        Ok(())
    }
}
