//! Small SPIR-V 1.0 writer for Vulkan vertex and fragment shaders. The subset
//! uses Shader capability only. All IDs, decorations and opcodes come from
//! the translator. Guest values can supply scalar literals and selectors.
use std::collections::BTreeMap;

pub(crate) type Id = u32;
pub(crate) const VOID: Id = 2;
pub(crate) const BOOL: Id = 3;
pub(crate) const I32: Id = 4;
pub(crate) const F32: Id = 5;
pub(crate) const V2: Id = 6;
pub(crate) const V3: Id = 7;
pub(crate) const V4: Id = 8;
pub(crate) const B4: Id = 9;
const EXT: Id = 1;
const FN_TYPE: Id = 10;
const MAIN: Id = 11;
const LABEL: Id = 12;
const INPUT: Id = 13;
const OUTPUT: Id = 14;
const PTR_UNIFORM: Id = 15;
pub(crate) const ZERO: Id = 16;
pub(crate) const ONE: Id = 17;
pub(crate) const ZEROS: Id = 18;
pub(crate) const ONES: Id = 19;

#[derive(Clone, Copy)]
pub(crate) enum Stage {
    Vertex,
    Fragment,
}

fn emit(stream: &mut Vec<u32>, op: u16, args: &[u32]) {
    stream.push(((args.len() as u32 + 1) << 16) | u32::from(op));
    stream.extend_from_slice(args);
}

pub(crate) struct Module {
    next: Id,
    stage: Stage,
    interfaces: Vec<Id>,
    decorations: Vec<u32>,
    globals: Vec<u32>,
    body: Vec<u32>,
    constants: BTreeMap<(Id, u32), Id>,
}
impl Module {
    pub fn new(stage: Stage) -> Self {
        let mut m = Self {
            next: 20,
            stage,
            interfaces: vec![],
            decorations: vec![],
            globals: vec![],
            body: vec![],
            constants: BTreeMap::new(),
        };
        let g = &mut m.globals;
        emit(g, 19, &[VOID]);
        emit(g, 20, &[BOOL]);
        emit(g, 21, &[I32, 32, 1]);
        emit(g, 22, &[F32, 32]);
        for (id, ty, n) in [(V2, F32, 2), (V3, F32, 3), (V4, F32, 4), (B4, BOOL, 4)] {
            emit(g, 23, &[id, ty, n]);
        }
        emit(g, 33, &[FN_TYPE, VOID]);
        for (id, storage) in [(INPUT, 1), (OUTPUT, 3), (PTR_UNIFORM, 2)] {
            emit(g, 32, &[id, storage, V4]);
        }
        for (id, v, vec_id) in [(ZERO, 0f32, ZEROS), (ONE, 1., ONES)] {
            emit(g, 43, &[F32, id, v.to_bits()]);
            emit(g, 44, &[V4, vec_id, id, id, id, id]);
            m.constants.insert((F32, v.to_bits()), id);
        }
        emit(&mut m.body, 54, &[VOID, MAIN, 0, FN_TYPE]);
        emit(&mut m.body, 248, &[LABEL]);
        m
    }
    fn id(&mut self) -> Id {
        let id = self.next;
        self.next += 1;
        id
    }
    fn interface(&mut self, output: bool, location: Option<u32>) -> Id {
        let id = self.id();
        let (pointer, storage) = if output { (OUTPUT, 3) } else { (INPUT, 1) };
        emit(&mut self.globals, 59, &[pointer, id, storage]);
        self.interfaces.push(id);
        if let Some(loc) = location {
            emit(&mut self.decorations, 71, &[id, 30, loc]);
        } else {
            emit(&mut self.decorations, 71, &[id, 11, 0]);
        } // BuiltIn Position
        id
    }
    pub fn input(&mut self, location: u32) -> Id {
        let id = self.interface(false, Some(location));
        self.op(61, V4, &[id])
    }
    pub fn store(&mut self, location: Option<u32>, value: Id) {
        let id = self.interface(true, location);
        emit(&mut self.body, 62, &[id, value]);
    }
    fn binding(&mut self, id: Id, binding: u32) {
        emit(&mut self.decorations, 71, &[id, 34, 0]);
        emit(&mut self.decorations, 71, &[id, 33, binding]);
    }
    /// std140 block of vec4 uniforms.
    pub fn uniforms(&mut self, binding: u32, count: u32) -> Id {
        let n = self.int(count);
        let array = self.id();
        let block = self.id();
        let pointer = self.id();
        let id = self.id();
        emit(&mut self.globals, 28, &[array, V4, n]);
        emit(&mut self.globals, 30, &[block, array]);
        emit(&mut self.globals, 32, &[pointer, 2, block]);
        emit(&mut self.globals, 59, &[pointer, id, 2]);
        emit(&mut self.decorations, 71, &[array, 6, 16]); // ArrayStride
        emit(&mut self.decorations, 71, &[block, 2]); // Block
        emit(&mut self.decorations, 72, &[block, 0, 35, 0]); // member offset
        self.binding(id, binding);
        id
    }
    pub fn uniform(&mut self, block: Id, index: Id) -> Id {
        let member = self.int(0);
        let ptr = self.op(65, PTR_UNIFORM, &[block, member, index]);
        self.op(61, V4, &[ptr])
    }
    pub fn texture(&mut self, binding: u32, uv: Id) -> Id {
        let image = self.id();
        let sampler = self.id();
        let pointer = self.id();
        let id = self.id();
        emit(&mut self.globals, 25, &[image, F32, 1, 0, 0, 0, 1, 0]);
        emit(&mut self.globals, 27, &[sampler, image]);
        emit(&mut self.globals, 32, &[pointer, 0, sampler]);
        emit(&mut self.globals, 59, &[pointer, id, 0]);
        self.binding(id, binding);
        let object = self.op(61, sampler, &[id]);
        self.op(87, V4, &[object, uv])
    }
    fn literal(&mut self, ty: Id, value: u32) -> Id {
        if let Some(&id) = self.constants.get(&(ty, value)) {
            return id;
        }
        let id = self.id();
        emit(&mut self.globals, 43, &[ty, id, value]);
        self.constants.insert((ty, value), id);
        id
    }
    pub fn float(&mut self, value: f32) -> Id {
        self.literal(F32, value.to_bits())
    }
    pub fn int(&mut self, value: u32) -> Id {
        self.literal(I32, value)
    }
    pub fn op(&mut self, op: u16, ty: Id, args: &[Id]) -> Id {
        let id = self.id();
        self.body
            .extend([((args.len() as u32 + 3) << 16) | u32::from(op), ty, id]);
        self.body.extend_from_slice(args);
        if matches!(op, 129 | 131 | 133) {
            emit(&mut self.decorations, 71, &[id, 42]); // NoContraction
        }
        id
    }
    pub fn math(&mut self, code: u32, ty: Id, args: &[Id]) -> Id {
        let mut operands = vec![EXT, code];
        operands.extend_from_slice(args);
        self.op(12, ty, &operands)
    }
    pub fn lane(&mut self, v: Id, i: u32) -> Id {
        self.op(81, F32, &[v, i])
    }
    pub fn vector(&mut self, parts: [Id; 4]) -> Id {
        self.op(80, V4, &parts)
    }
    pub fn splat(&mut self, value: Id) -> Id {
        self.vector([value; 4])
    }
    pub fn shuffle(&mut self, a: Id, b: Id, [x, y, z, w]: [u32; 4]) -> Id {
        self.op(79, V4, &[a, b, x, y, z, w])
    }
    pub fn clamp(&mut self, v: Id) -> Id {
        self.math(43, V4, &[v, ZEROS, ONES])
    }
    pub fn finish(mut self) -> Vec<u32> {
        emit(&mut self.body, 253, &[]);
        emit(&mut self.body, 56, &[]);
        let mut words = vec![0x07230203, 0x10000, 0, self.next, 0];
        emit(&mut words, 17, &[1]); // Shader
        emit(
            &mut words,
            11,
            &[EXT, 0x4c534c47, 0x6474732e, 0x3035342e, 0],
        ); // GLSL.std.450
        emit(&mut words, 14, &[0, 1]); // Logical, GLSL450
        let stage = match self.stage {
            Stage::Vertex => 0,
            Stage::Fragment => 4,
        };
        let mut entry = vec![stage, MAIN, u32::from_le_bytes(*b"main"), 0];
        entry.extend(self.interfaces);
        emit(&mut words, 15, &entry);
        if stage == 4 {
            emit(&mut words, 16, &[MAIN, 7]);
        } // OriginUpperLeft
        words.extend(self.decorations);
        words.extend(self.globals);
        words.extend(self.body);
        words
    }
}
