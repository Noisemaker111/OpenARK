//! The recorded frame as ready-to-issue D3D11 calls, holding live objects so replaying costs only the calls.
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Stage {
    Vs,
    Hs,
    Ds,
    Gs,
    Ps,
    Cs,
}
pub const STAGES: [(Stage, &str); 6] =
    [(Stage::Vs, "VS"), (Stage::Hs, "HS"), (Stage::Ds, "DS"), (Stage::Gs, "GS"), (Stage::Ps, "PS"), (Stage::Cs, "CS")];

#[derive(Clone, PartialEq)]
pub enum Shader {
    Vs(ID3D11VertexShader),
    Hs(ID3D11HullShader),
    Ds(ID3D11DomainShader),
    Gs(ID3D11GeometryShader),
    Ps(ID3D11PixelShader),
    Cs(ID3D11ComputeShader),
}

#[derive(Clone, PartialEq)]
pub enum Op {
    Shader(Stage, Option<Shader>),
    ConstantBuffers(Stage, u32, Vec<Option<ID3D11Buffer>>),
    Views(Stage, u32, Vec<Option<ID3D11ShaderResourceView>>),
    Samplers(Stage, u32, Vec<Option<ID3D11SamplerState>>),
    CsUavs(u32, Vec<Option<ID3D11UnorderedAccessView>>, Vec<u32>),
    InputLayout(Option<ID3D11InputLayout>),
    VertexBuffers(u32, Vec<Option<ID3D11Buffer>>, Vec<u32>, Vec<u32>),
    IndexBuffer(Option<ID3D11Buffer>, DXGI_FORMAT, u32),
    Topology(D3D_PRIMITIVE_TOPOLOGY),
    Viewports(Vec<D3D11_VIEWPORT>),
    Scissors(Vec<windows::Win32::Foundation::RECT>),
    Raster(Option<ID3D11RasterizerState>),
    Blend(Option<ID3D11BlendState>, [f32; 4], u32),
    DepthStencil(Option<ID3D11DepthStencilState>, u32),
    Targets(Vec<Option<ID3D11RenderTargetView>>, Option<ID3D11DepthStencilView>),
    TargetsAndUavs(Vec<Option<ID3D11RenderTargetView>>, Option<ID3D11DepthStencilView>, u32, Vec<Option<ID3D11UnorderedAccessView>>, Vec<u32>),
    StreamOut(Vec<Option<ID3D11Buffer>>, Vec<u32>),
    Draw(u32, u32),
    DrawIndexed(u32, u32, i32),
    DrawInstanced(u32, u32, u32, u32),
    DrawIndexedInstanced(u32, u32, u32, i32, u32),
    DrawIndirect(ID3D11Buffer, u32),
    DrawIndexedIndirect(ID3D11Buffer, u32),
    DrawAuto,
    Dispatch(u32, u32, u32),
    DispatchIndirect(ID3D11Buffer, u32),
    ClearTarget(ID3D11RenderTargetView, [f32; 4]),
    ClearDepth(ID3D11DepthStencilView, u32, f32, u8),
    ClearUavUint(ID3D11UnorderedAccessView, [u32; 4]),
    ClearUavFloat(ID3D11UnorderedAccessView, [f32; 4]),
    Copy(ID3D11Resource, ID3D11Resource),
    CopyRegion(ID3D11Resource, u32, [u32; 3], ID3D11Resource, u32, Option<D3D11_BOX>),
    CopyStructureCount(ID3D11Buffer, u32, ID3D11UnorderedAccessView),
    Resolve(ID3D11Resource, u32, ID3D11Resource, u32, DXGI_FORMAT),
    Update(ID3D11Resource, u32, Option<D3D11_BOX>, u32, u32, usize),
    /// A Map/Unmap pair with the bytes the game wrote: subresource, map type, first byte, blob.
    Write(ID3D11Resource, u32, D3D11_MAP, u32, usize),
    GenerateMips(ID3D11ShaderResourceView),
    Begin(ID3D11Asynchronous),
    End(ID3D11Asynchronous),
    Predicate(Option<ID3D11Predicate>, bool),
    ClearState,
    Flush,
    /// Closes the deferred context's work into list `usize`.
    Finish(usize, bool),
    Execute(usize, bool),
    /// The end of the visible frame (the present itself is not replayed).
    Present,
}

impl Op {
    /// Draws, dispatches, clears and copies: the calls that make the GPU work.
    pub fn is_work(&self) -> bool {
        self.is_draw()
            || matches!(
                self,
                Op::Dispatch(..)
                    | Op::DispatchIndirect(..)
                    | Op::ClearTarget(..)
                    | Op::ClearDepth(..)
                    | Op::ClearUavUint(..)
                    | Op::ClearUavFloat(..)
                    | Op::Copy(..)
                    | Op::CopyRegion(..)
                    | Op::Resolve(..)
                    | Op::GenerateMips(..)
            )
    }
    pub fn is_draw(&self) -> bool {
        matches!(
            self,
            Op::Draw(..)
                | Op::DrawIndexed(..)
                | Op::DrawInstanced(..)
                | Op::DrawIndexedInstanced(..)
                | Op::DrawIndirect(..)
                | Op::DrawIndexedIndirect(..)
                | Op::DrawAuto
        )
    }

    /// Vertices or indices per instance, and instances, of a draw whose size the recording gives.
    pub fn amount(&self) -> (u32, u32) {
        match self {
            Op::Draw(n, _) | Op::DrawIndexed(n, ..) => (*n, 1),
            Op::DrawInstanced(n, i, ..) | Op::DrawIndexedInstanced(n, i, ..) => (*n, *i),
            _ => (0, 0),
        }
    }

    /// Issues the call. `lists` holds the command lists finished so far in this frame.
    ///
    /// # Safety
    /// The objects must belong to the device `c` came from.
    pub unsafe fn issue(&self, c: &ID3D11DeviceContext, blobs: &[Vec<u8>], lists: &mut [Option<ID3D11CommandList>]) {
        macro_rules! per_stage {
            ($stage:expr, $slot:expr, $v:expr, $vs:ident, $hs:ident, $ds:ident, $gs:ident, $ps:ident, $cs:ident) => {
                match $stage {
                    Stage::Vs => c.$vs($slot, $v),
                    Stage::Hs => c.$hs($slot, $v),
                    Stage::Ds => c.$ds($slot, $v),
                    Stage::Gs => c.$gs($slot, $v),
                    Stage::Ps => c.$ps($slot, $v),
                    Stage::Cs => c.$cs($slot, $v),
                }
            };
        }
        let counts = |v: &Vec<u32>| (!v.is_empty()).then_some(v.as_ptr());
        unsafe {
            match self {
                Op::Shader(_, Some(s)) => match s {
                    Shader::Vs(s) => c.VSSetShader(s, None),
                    Shader::Hs(s) => c.HSSetShader(s, None),
                    Shader::Ds(s) => c.DSSetShader(s, None),
                    Shader::Gs(s) => c.GSSetShader(s, None),
                    Shader::Ps(s) => c.PSSetShader(s, None),
                    Shader::Cs(s) => c.CSSetShader(s, None),
                },
                Op::Shader(stage, None) => match stage {
                    Stage::Vs => c.VSSetShader(None, None),
                    Stage::Hs => c.HSSetShader(None, None),
                    Stage::Ds => c.DSSetShader(None, None),
                    Stage::Gs => c.GSSetShader(None, None),
                    Stage::Ps => c.PSSetShader(None, None),
                    Stage::Cs => c.CSSetShader(None, None),
                },
                Op::ConstantBuffers(s, at, v) => per_stage!(
                    s, *at, Some(v), VSSetConstantBuffers, HSSetConstantBuffers, DSSetConstantBuffers, GSSetConstantBuffers,
                    PSSetConstantBuffers, CSSetConstantBuffers
                ),
                Op::Views(s, at, v) => per_stage!(
                    s, *at, Some(v), VSSetShaderResources, HSSetShaderResources, DSSetShaderResources, GSSetShaderResources,
                    PSSetShaderResources, CSSetShaderResources
                ),
                Op::Samplers(s, at, v) => {
                    per_stage!(s, *at, Some(v), VSSetSamplers, HSSetSamplers, DSSetSamplers, GSSetSamplers, PSSetSamplers, CSSetSamplers)
                }
                Op::CsUavs(at, v, n) => c.CSSetUnorderedAccessViews(*at, v.len() as u32, Some(v.as_ptr()), counts(n)),
                Op::InputLayout(l) => c.IASetInputLayout(l.as_ref()),
                Op::VertexBuffers(at, v, strides, offsets) => {
                    c.IASetVertexBuffers(*at, v.len() as u32, Some(v.as_ptr()), Some(strides.as_ptr()), Some(offsets.as_ptr()))
                }
                Op::IndexBuffer(b, f, o) => c.IASetIndexBuffer(b.as_ref(), *f, *o),
                Op::Topology(t) => c.IASetPrimitiveTopology(*t),
                Op::Viewports(v) => c.RSSetViewports(Some(v)),
                Op::Scissors(v) => c.RSSetScissorRects(Some(v)),
                Op::Raster(s) => c.RSSetState(s.as_ref()),
                Op::Blend(s, f, m) => c.OMSetBlendState(s.as_ref(), Some(f), *m),
                Op::DepthStencil(s, r) => c.OMSetDepthStencilState(s.as_ref(), *r),
                Op::Targets(t, d) => c.OMSetRenderTargets(Some(t), d.as_ref()),
                Op::TargetsAndUavs(t, d, at, u, n) => {
                    c.OMSetRenderTargetsAndUnorderedAccessViews(Some(t), d.as_ref(), *at, u.len() as u32, Some(u.as_ptr()), counts(n))
                }
                Op::StreamOut(b, o) => c.SOSetTargets(b.len() as u32, Some(b.as_ptr()), Some(o.as_ptr())),
                Op::Draw(n, v) => c.Draw(*n, *v),
                Op::DrawIndexed(n, i, v) => c.DrawIndexed(*n, *i, *v),
                Op::DrawInstanced(n, k, v, i) => c.DrawInstanced(*n, *k, *v, *i),
                Op::DrawIndexedInstanced(n, k, i, v, s) => c.DrawIndexedInstanced(*n, *k, *i, *v, *s),
                Op::DrawIndirect(b, o) => c.DrawInstancedIndirect(b, *o),
                Op::DrawIndexedIndirect(b, o) => c.DrawIndexedInstancedIndirect(b, *o),
                Op::DrawAuto => c.DrawAuto(),
                Op::Dispatch(x, y, z) => c.Dispatch(*x, *y, *z),
                Op::DispatchIndirect(b, o) => c.DispatchIndirect(b, *o),
                Op::ClearTarget(v, f) => c.ClearRenderTargetView(v, f),
                Op::ClearDepth(v, flags, d, s) => c.ClearDepthStencilView(v, *flags, *d, *s),
                Op::ClearUavUint(v, n) => c.ClearUnorderedAccessViewUint(v, n),
                Op::ClearUavFloat(v, n) => c.ClearUnorderedAccessViewFloat(v, n),
                Op::Copy(d, s) => c.CopyResource(d, s),
                Op::CopyRegion(d, ds, at, s, ss, b) => {
                    c.CopySubresourceRegion(d, *ds, at[0], at[1], at[2], s, *ss, b.as_ref().map(|b| b as *const _))
                }
                Op::CopyStructureCount(b, o, u) => c.CopyStructureCount(b, *o, u),
                Op::Resolve(d, ds, s, ss, f) => c.ResolveSubresource(d, *ds, s, *ss, *f),
                Op::Update(r, sub, b, row, depth, blob) => {
                    if !blobs[*blob].is_empty() {
                        c.UpdateSubresource(r, *sub, b.as_ref().map(|b| b as *const _), blobs[*blob].as_ptr() as _, *row, *depth)
                    }
                }
                Op::Write(r, sub, kind, at, blob) => {
                    let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                    if c.Map(r, *sub, *kind, 0, Some(&mut m)).is_ok() {
                        let b = &blobs[*blob];
                        std::ptr::copy_nonoverlapping(b.as_ptr(), (m.pData as *mut u8).add(*at as usize), b.len());
                        c.Unmap(r, *sub);
                    }
                }
                Op::GenerateMips(v) => c.GenerateMips(v),
                Op::Begin(q) => c.Begin(q),
                Op::End(q) => c.End(q),
                Op::Predicate(p, v) => c.SetPredication(p.as_ref(), *v),
                Op::ClearState => c.ClearState(),
                Op::Flush => c.Flush(),
                Op::Finish(i, restore) => {
                    let _ = c.FinishCommandList(*restore, Some(&mut lists[*i]));
                }
                Op::Execute(i, restore) => {
                    if let Some(l) = &lists[*i] {
                        c.ExecuteCommandList(l, *restore);
                    }
                }
                Op::Present => {}
            }
        }
    }
}
